//! Property tests: `instruction_to_term -> from_term == original`, plus
//! printer smoke checks.
//!
//! For every `Instruction` variant, generate a random instance, convert it
//! to the `Term` the parser would have consumed, wrap it in a minimal appup,
//! and assert that `from_term` reproduces the original value. Each generated
//! instruction is also printed (`print_instruction`) and checked for
//! non-empty ASCII output; selected concrete cases additionally re-parse the
//! printed source and compare terms (`test_print_parse_bare_atom_instructions`,
//! `test_print_appup_with_downgrades`, and the regression suite).
//!
//! `print_instruction` emits source-level Erlang; the term the tests hand to
//! `from_term` is built directly with the ETF constructors, which is exactly
//! what the printed output represents, which keeps the parse leg
//! independent of the print leg.

use erly_etf::Term;
use erly_release::appup::{
    AddModuleInstruction, ApplicationStartType, Change, CodeChangeMode, DeleteModuleInstruction,
    Instruction, LoadModuleInstruction, ModType, PurgeKind, SuspendTarget, SuspendTimeout,
    SyncNodesSource, UpdateInstruction, Version, VersionedInstructions, from_term,
    print_instruction,
};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Term builders (mirrors parse.rs logic in reverse)
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

/// Build a charlist `Term` from `s`. Callers pass ASCII only: the string is
/// mapped byte by byte into small integers, which equals codepoint-by-codepoint
/// construction exactly in the ASCII domain.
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
                // Use BigInt for large values -- the parser handles this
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

fn change_term(c: &Change) -> Term {
    match c {
        Change::Soft => atom_term("soft"),
        Change::Advanced(extra) => Term::Tuple(vec![atom_term("advanced"), extra.clone()]),
    }
}

/// Convert an `Instruction` back to the `Term` the parser would have
/// consumed. This is the inverse of `parse_instruction`.
fn instruction_to_term(instr: &Instruction) -> Term {
    match instr {
        Instruction::Restart => atom_term("restart"),
        Instruction::Reboot => atom_term("reboot"),
        Instruction::PointOfNoReturn => atom_term("point_of_no_return"),
        Instruction::RestartNewEmulator => atom_term("restart_new_emulator"),
        Instruction::RestartEmulator => atom_term("restart_emulator"),

        Instruction::Update(u) => update_to_term(u),
        Instruction::LoadModule(l) => Term::Tuple(vec![
            atom_term("load_module"),
            Term::Atom(l.module.clone()),
            purge_kind_term(l.pre_purge),
            purge_kind_term(l.post_purge),
            atom_list_term(&l.dep_modules),
        ]),
        Instruction::AddModule(a) => Term::Tuple(vec![
            atom_term("add_module"),
            Term::Atom(a.module.clone()),
            atom_list_term(&a.dep_modules),
        ]),
        Instruction::DeleteModule(d) => Term::Tuple(vec![
            atom_term("delete_module"),
            Term::Atom(d.module.clone()),
            atom_list_term(&d.dep_modules),
        ]),
        Instruction::AddApplication(a) => {
            let start_type_atom = match a.start_type {
                ApplicationStartType::Permanent => "permanent",
                ApplicationStartType::Transient => "transient",
                ApplicationStartType::Temporary => "temporary",
                ApplicationStartType::Load => "load",
                ApplicationStartType::None => "none",
            };
            Term::Tuple(vec![
                atom_term("add_application"),
                Term::Atom(a.application.clone()),
                atom_term(start_type_atom),
            ])
        }
        Instruction::RemoveApplication { application } => Term::Tuple(vec![
            atom_term("remove_application"),
            Term::Atom(application.clone()),
        ]),
        Instruction::RestartApplication { application } => Term::Tuple(vec![
            atom_term("restart_application"),
            Term::Atom(application.clone()),
        ]),
        Instruction::LoadObjectCode {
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
        Instruction::Load(l) => Term::Tuple(vec![
            atom_term("load"),
            Term::Tuple(vec![
                Term::Atom(l.module.clone()),
                purge_kind_term(l.pre_purge),
                purge_kind_term(l.post_purge),
            ]),
        ]),
        Instruction::Remove(r) => Term::Tuple(vec![
            atom_term("remove"),
            Term::Tuple(vec![
                Term::Atom(r.module.clone()),
                purge_kind_term(r.pre_purge),
                purge_kind_term(r.post_purge),
            ]),
        ]),
        Instruction::Purge(mods) => Term::Tuple(vec![atom_term("purge"), atom_list_term(mods)]),
        Instruction::Suspend(targets) => {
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
        Instruction::Resume(mods) => Term::Tuple(vec![atom_term("resume"), atom_list_term(mods)]),
        Instruction::CodeChange { mode, targets } => {
            let target_terms = targets
                .iter()
                .map(|(m, e)| Term::Tuple(vec![Term::Atom(m.clone()), e.clone()]))
                .collect();
            let mode_term = match mode {
                CodeChangeMode::Up => atom_term("up"),
                CodeChangeMode::Down => atom_term("down"),
            };
            Term::Tuple(vec![
                atom_term("code_change"),
                mode_term,
                proper_list_term(target_terms),
            ])
        }
        Instruction::Stop(mods) => Term::Tuple(vec![atom_term("stop"), atom_list_term(mods)]),
        Instruction::Start(mods) => Term::Tuple(vec![atom_term("start"), atom_list_term(mods)]),
        Instruction::SyncNodes { id, nodes } => {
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
        Instruction::Apply {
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

/// Convert an `UpdateInstruction` to the canonical 8-tuple wire form.
/// The round-trip test goes through `instruction_to_term` -> `from_term`,
/// so we always emit the fully-explicit form here (the parser normalises
/// all forms to the same struct, so any valid form round-trips).
fn update_to_term(u: &UpdateInstruction) -> Term {
    let mod_type_atom = match u.mod_type {
        ModType::Dynamic => "dynamic",
        ModType::Static => "static",
    };
    Term::Tuple(vec![
        atom_term("update"),
        Term::Atom(u.module.clone()),
        atom_term(mod_type_atom),
        suspend_timeout_term(&u.timeout),
        change_term(&u.change),
        purge_kind_term(u.pre_purge),
        purge_kind_term(u.post_purge),
        atom_list_term(&u.dep_modules),
    ])
}

// ---------------------------------------------------------------------------
// Build a top-level appup Term from a single instruction
// ---------------------------------------------------------------------------

fn wrap_in_appup(instr_term: Term) -> Term {
    Term::Tuple(vec![
        charlist_term("1.0"),
        proper_list_term(vec![Term::Tuple(vec![
            charlist_term("0.9"),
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

fn arb_mod_type() -> impl Strategy<Value = ModType> {
    prop_oneof![Just(ModType::Dynamic), Just(ModType::Static)]
}

fn arb_suspend_timeout() -> impl Strategy<Value = SuspendTimeout> {
    prop_oneof![
        Just(SuspendTimeout::Default),
        Just(SuspendTimeout::Infinity),
        // SmallInteger range (<= 255)
        (1u64..=255u64).prop_map(|n| SuspendTimeout::Millis(std::num::NonZeroU64::new(n).unwrap())),
        // Integer range (256 ..= i32::MAX)
        (256u64..=(i32::MAX as u64))
            .prop_map(|n| SuspendTimeout::Millis(std::num::NonZeroU64::new(n).unwrap())),
        // BigInt range (> i32::MAX): exercises the BigInt encoding path in
        // suspend_timeout_term and the BigInt parsing path in parse_timeout.
        ((i32::MAX as u64 + 1)..=u64::MAX)
            .prop_map(|n| SuspendTimeout::Millis(std::num::NonZeroU64::new(n).unwrap())),
    ]
}

fn arb_change() -> impl Strategy<Value = Change> {
    prop_oneof![
        Just(Change::Soft),
        arb_atom().prop_map(|a| Change::Advanced(Term::Atom(a))),
        // extra can be any term; these shapes exercise the advanced-extra
        // round-trip path across the simple term families (previously
        // under-covered).
        Just(Change::Advanced(Term::Nil)),
        (0u8..=100).prop_map(|n| Change::Advanced(Term::SmallInteger(n))),
        arb_atom_vec().prop_map(|atoms| {
            let elems: Vec<Term> = atoms.into_iter().map(Term::Atom).collect();
            Change::Advanced(if elems.is_empty() {
                Term::Nil
            } else {
                Term::List {
                    elements: elems,
                    tail: Box::new(Term::Nil),
                }
            })
        }),
        // A tuple payload carrying an atom and an integer.
        (arb_atom(), 0u8..=100u8).prop_map(|(a, n)| {
            Change::Advanced(Term::Tuple(vec![Term::Atom(a), Term::SmallInteger(n)]))
        }),
    ]
}

fn arb_atom_vec() -> impl Strategy<Value = Vec<Atom>> {
    prop::collection::vec(arb_atom(), 0..=3)
}

fn arb_version_str() -> impl Strategy<Value = String> {
    "[0-9]{1,3}\\.[0-9]{1,3}".prop_map(|s| s)
}

fn arb_update() -> impl Strategy<Value = Instruction> {
    (
        arb_atom(),
        arb_mod_type(),
        arb_suspend_timeout(),
        arb_change(),
        arb_purge_kind(),
        arb_purge_kind(),
        arb_atom_vec(),
    )
        .prop_map(
            |(module, mod_type, timeout, change, pre_purge, post_purge, dep_modules)| {
                // The round trip emits the fully-explicit 8-tuple wire form,
                // so every field combination is generated as-is; the
                // supervisor shorthand and its canonical field values are
                // covered by the short-form property below.
                Instruction::Update(UpdateInstruction {
                    module,
                    mod_type,
                    timeout,
                    change,
                    pre_purge,
                    post_purge,
                    dep_modules,
                })
            },
        )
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

fn arb_app_start_type() -> impl Strategy<Value = ApplicationStartType> {
    prop_oneof![
        Just(ApplicationStartType::Permanent),
        Just(ApplicationStartType::Transient),
        Just(ApplicationStartType::Temporary),
        Just(ApplicationStartType::Load),
        Just(ApplicationStartType::None),
    ]
}

fn arb_instruction() -> impl Strategy<Value = Instruction> {
    prop_oneof![
        // Bare atoms
        Just(Instruction::Restart),
        Just(Instruction::Reboot),
        Just(Instruction::PointOfNoReturn),
        Just(Instruction::RestartNewEmulator),
        Just(Instruction::RestartEmulator),
        // update
        arb_update(),
        // load_module
        (
            arb_atom(),
            arb_purge_kind(),
            arb_purge_kind(),
            arb_atom_vec()
        )
            .prop_map(|(module, pre_purge, post_purge, dep_modules)| {
                Instruction::LoadModule(erly_release::appup::LoadModuleInstruction {
                    module,
                    pre_purge,
                    post_purge,
                    dep_modules,
                })
            }),
        // add_module
        (arb_atom(), arb_atom_vec()).prop_map(|(module, dep_modules)| {
            Instruction::AddModule(erly_release::appup::AddModuleInstruction {
                module,
                dep_modules,
            })
        }),
        // delete_module
        (arb_atom(), arb_atom_vec()).prop_map(|(module, dep_modules)| {
            Instruction::DeleteModule(erly_release::appup::DeleteModuleInstruction {
                module,
                dep_modules,
            })
        }),
        // add_application
        (arb_atom(), arb_app_start_type()).prop_map(|(application, start_type)| {
            Instruction::AddApplication(erly_release::appup::AddApplicationInstruction {
                application,
                start_type,
            })
        }),
        // remove_application
        arb_atom().prop_map(|application| Instruction::RemoveApplication { application }),
        // restart_application
        arb_atom().prop_map(|application| Instruction::RestartApplication { application }),
        // load_object_code
        (arb_atom(), arb_version_str(), arb_atom_vec()).prop_map(|(application, vsn, modules)| {
            Instruction::LoadObjectCode {
                application,
                vsn: Version(vsn),
                modules,
            }
        }),
        // load (low)
        (arb_atom(), arb_purge_kind(), arb_purge_kind()).prop_map(
            |(module, pre_purge, post_purge)| {
                Instruction::Load(erly_release::appup::LoadLowInstruction {
                    module,
                    pre_purge,
                    post_purge,
                })
            }
        ),
        // remove (low)
        (arb_atom(), arb_purge_kind(), arb_purge_kind()).prop_map(
            |(module, pre_purge, post_purge)| {
                Instruction::Remove(erly_release::appup::RemoveLowInstruction {
                    module,
                    pre_purge,
                    post_purge,
                })
            }
        ),
        // purge
        arb_atom_vec().prop_map(Instruction::Purge),
        // suspend
        prop::collection::vec(arb_suspend_target(), 0..=3).prop_map(Instruction::Suspend),
        // resume
        arb_atom_vec().prop_map(Instruction::Resume),
        // code_change with extra as atom (base case)
        (
            arb_code_change_mode(),
            prop::collection::vec((arb_atom(), arb_atom().prop_map(Term::Atom)), 0..=2)
        )
            .prop_map(|(mode, targets)| Instruction::CodeChange { mode, targets }),
        // code_change with extra as nil or list (wider extra shapes)
        (
            arb_code_change_mode(),
            prop::collection::vec(
                (
                    arb_atom(),
                    prop_oneof![
                        Just(Term::Nil),
                        arb_atom_vec().prop_map(|atoms| {
                            let elems: Vec<Term> = atoms.into_iter().map(Term::Atom).collect();
                            if elems.is_empty() {
                                Term::Nil
                            } else {
                                Term::List {
                                    elements: elems,
                                    tail: Box::new(Term::Nil),
                                }
                            }
                        }),
                    ],
                ),
                0..=2,
            )
        )
            .prop_map(|(mode, targets)| Instruction::CodeChange { mode, targets }),
        // stop
        arb_atom_vec().prop_map(Instruction::Stop),
        // start
        arb_atom_vec().prop_map(Instruction::Start),
        // sync_nodes (explicit): the id slot is `term()`, so both atom and
        // integer identifiers are generated.
        prop_oneof![
            arb_atom().prop_map(Term::Atom),
            (0u8..=100u8).prop_map(Term::SmallInteger),
        ]
        .prop_flat_map(|id| (Just(id), arb_atom_vec()))
        .prop_map(|(id, nodes)| Instruction::SyncNodes {
            id,
            nodes: SyncNodesSource::Explicit(nodes),
        }),
        // sync_nodes (mfa): the id slot varies and the MFA argument list
        // is generated 0..=3 atoms (opaque identifiers).
        prop_oneof![
            arb_atom().prop_map(Term::Atom),
            (0u8..=100u8).prop_map(Term::SmallInteger),
        ]
        .prop_flat_map(|id| (Just(id), arb_atom(), arb_atom(), arb_atom_vec()))
        .prop_map(|(id, m, f, arg_atoms)| Instruction::SyncNodes {
            id,
            nodes: SyncNodesSource::Mfa {
                module: m,
                function: f,
                args: arg_atoms.into_iter().map(Term::Atom).collect(),
            },
        }),
        // apply: arguments of length 0..=3 atoms (previously always empty)
        (arb_atom(), arb_atom(), arb_atom_vec()).prop_map(|(module, function, arg_atoms)| {
            let args: Vec<Term> = arg_atoms.into_iter().map(Term::Atom).collect();
            Instruction::Apply {
                module,
                function,
                args,
            }
        }),
    ]
}

// ---------------------------------------------------------------------------
// The round-trip property test
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_instruction_round_trip(instr in arb_instruction()) {
        // Step 1: convert the instruction to a Term (the wire representation).
        let term = instruction_to_term(&instr);

        // Step 2: wrap in a minimal appup.
        let appup_term = wrap_in_appup(term);

        // Step 3: parse back through from_term.
        let appup = from_term(appup_term)
            .expect("from_term should succeed for a well-formed instruction term");

        let parsed = &appup.upgrades[0].instructions[0];

        // Step 4: assert structural equality.
        assert_eq!(
            parsed, &instr,
            "round-trip failed: parsed {parsed:?} != original {instr:?}"
        );

        // Step 5: verify print_instruction produces non-empty ASCII for every
        // instruction variant. The full print -> parse round-trip
        // (from_source_bytes(print_instruction(...))) is a tracked follow-on;
        // this guards against a silent printer failure (empty output, non-ASCII
        // bytes) without requiring the erl-term round-trip here.
        let printed = print_instruction(&instr);
        assert!(
            !printed.is_empty(),
            "print_instruction returned empty string for {instr:?}"
        );
        assert!(
            printed.is_ascii(),
            "print_instruction returned non-ASCII for {instr:?}: {printed:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Print -> parse round-trip test
//
// For selected concrete instructions, verify that printing and then
// parsing back (via our term builder) gives the same result. This tests
// that the printer emits a term that our parser accepts.
// ---------------------------------------------------------------------------

#[test]
fn test_print_parse_bare_atom_instructions() {
    for instr in &[
        Instruction::Restart,
        Instruction::Reboot,
        Instruction::PointOfNoReturn,
        Instruction::RestartNewEmulator,
        Instruction::RestartEmulator,
    ] {
        let printed = print_instruction(instr);
        // The printed text must parse back to exactly this instruction's
        // term: the printed form of a bare atom is the atom itself.
        let term_repr = instruction_to_term(instr);
        let reparsed = erly_etf::consult::parse_term(format!("{printed}.").as_bytes())
            .unwrap_or_else(|e| {
                panic!("printed {instr:?} does not re-parse: {e}; printed: {printed:?}")
            });
        assert_eq!(
            reparsed, term_repr,
            "printed text diverges from the instruction term: {printed:?}"
        );
        // The typed round trip through the appup parser still holds.
        let appup_term = wrap_in_appup(term_repr);
        let parsed_appup = from_term(appup_term).unwrap();
        assert_eq!(&parsed_appup.upgrades[0].instructions[0], instr);
        assert!(!printed.is_empty());
        assert!(
            printed.is_ascii(),
            "printed {instr:?} is not ASCII: {printed:?}"
        );
    }
    assert_eq!(print_instruction(&Instruction::Restart), "restart");
    assert_eq!(print_instruction(&Instruction::Reboot), "reboot");
}

#[test]
fn test_print_appup_round_trip() {
    // Build a small appup, print it, verify the print is syntactically
    // sensible by checking it starts and ends with the expected structure.
    use erly_release::appup::{Appup, VersionMatch, print_appup};

    let appup = Appup {
        current_vsn: Version("2.0".to_string()),
        upgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Exact(Version("1.0".to_string())),
            instructions: vec![Instruction::RestartNewEmulator],
        }],
        downgrades: vec![],
    };

    let printed = print_appup(&appup);
    // Must start with `{` and end with `.`.
    assert!(printed.starts_with('{'), "expected {{, got: {printed}");
    assert!(
        printed.ends_with('.'),
        "expected trailing ., got: {printed}"
    );
    // Must contain the version string and the instruction atom.
    assert!(printed.contains("2.0"), "missing current vsn: {printed}");
    assert!(
        printed.contains("restart_new_emulator"),
        "missing instruction: {printed}"
    );
    // The printed file must re-parse to the exact typed value.
    let reparsed =
        erly_release::appup::from_source_bytes(printed.as_bytes()).expect("printed appup parses");
    assert_eq!(
        reparsed, appup,
        "print -> parse diverged; printed:\n{printed}"
    );
}

#[test]
fn test_print_appup_with_downgrades() {
    // Verify that print_appup correctly renders non-empty downgrade
    // entries at their own slots. The upgrade and downgrade entries are
    // deliberately distinct (different version matches, different
    // instructions) and the printed output must re-parse to the exact
    // typed value, so repeated upgrade content cannot satisfy a
    // downgrade check.
    use erly_release::appup::{Appup, VersionMatch, from_source_bytes, print_appup};

    let appup = Appup {
        current_vsn: Version("2.0".to_string()),
        upgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Exact(Version("1.0".to_string())),
            instructions: vec![Instruction::RestartNewEmulator],
        }],
        downgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Exact(Version("0.9".to_string())),
            instructions: vec![Instruction::Restart],
        }],
    };

    let printed = print_appup(&appup);
    assert!(printed.starts_with('{'), "expected {{, got: {printed}");
    assert!(
        printed.ends_with('.'),
        "expected trailing ., got: {printed}"
    );
    assert!(printed.contains("2.0"), "missing current vsn: {printed}");

    let reparsed =
        from_source_bytes(printed.as_bytes()).expect("printed appup must re-parse cleanly");
    assert_eq!(
        reparsed, appup,
        "print -> parse must reproduce the upgrade and downgrade entries at their \
         own slots; printed:\n{printed}"
    );
}

#[test]
fn test_print_appup_version_regex() {
    // Verify that VersionMatch::Regex entries are printed as Erlang binary
    // literals and that the \xNN escaping path fires for non-printable bytes.
    use erly_release::appup::{Appup, VersionMatch, VersionRegex, print_appup};

    // Printable regex (typical case: `^1\.0$`).
    let printable_regex = b"^1\\.0$".to_vec();
    let appup_printable = Appup {
        current_vsn: Version("2.0".to_string()),
        upgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Regex(VersionRegex(printable_regex)),
            instructions: vec![Instruction::RestartNewEmulator],
        }],
        downgrades: vec![],
    };
    let printed = print_appup(&appup_printable);
    assert!(
        printed.contains("<<\""),
        "expected binary literal for regex, got: {printed}"
    );
    assert!(
        printed.is_ascii(),
        "printed regex appup is not ASCII: {printed:?}"
    );
    let reparsed_printable = erly_release::appup::from_source_bytes(printed.as_bytes())
        .expect("printed regex appup parses");
    assert_eq!(
        reparsed_printable, appup_printable,
        "printable regex bytes must survive print -> parse; printed:\n{printed}"
    );

    // Non-printable byte (0x01) -- exercises the \xNN escape branch.
    let nonprintable_regex = vec![b'^', 0x01, b'$'];
    let appup_nonprintable = Appup {
        current_vsn: Version("2.0".to_string()),
        upgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Regex(VersionRegex(nonprintable_regex)),
            instructions: vec![Instruction::RestartNewEmulator],
        }],
        downgrades: vec![],
    };
    let printed_np = print_appup(&appup_nonprintable);
    assert!(
        printed_np.contains("\\x01"),
        "expected \\x01 escape for byte 0x01, got: {printed_np}"
    );
    assert!(
        printed_np.is_ascii(),
        "printed non-printable regex appup is not ASCII: {printed_np:?}"
    );
    // The complete decoded regex bytes must survive the round trip.
    let reparsed_np = erly_release::appup::from_source_bytes(printed_np.as_bytes())
        .expect("printed non-printable regex appup parses");
    assert_eq!(
        reparsed_np, appup_nonprintable,
        "non-printable regex bytes must survive print -> parse; printed:\n{printed_np}"
    );
}

// ---------------------------------------------------------------------------
// Short-form proptest
//
// The existing `prop_instruction_round_trip` only exercises the canonical
// (fully-explicit) wire forms because `instruction_to_term` always emits
// those. This block adds a second proptest that generates short wire forms
// directly and verifies that the parser normalises them to the same struct
// as the expanded form.
//
// Property: parse(short_form_term) == expected_struct_with_defaults_filled_in
// ---------------------------------------------------------------------------

/// Build a 2-tuple update: `{update, Mod}` -- all fields at defaults.
fn update_2tuple(module: &Atom) -> Term {
    Term::Tuple(vec![atom_term("update"), Term::Atom(module.clone())])
}

/// Build a 3-tuple supervisor update: `{update, Mod, supervisor}`.
fn update_3tuple_supervisor(module: &Atom) -> Term {
    Term::Tuple(vec![
        atom_term("update"),
        Term::Atom(module.clone()),
        atom_term("supervisor"),
    ])
}

/// Build a 3-tuple change update: `{update, Mod, Change}`.
fn update_3tuple_change(module: &Atom, change: &Change) -> Term {
    Term::Tuple(vec![
        atom_term("update"),
        Term::Atom(module.clone()),
        change_term(change),
    ])
}

/// Build a 4-tuple update: `{update, Mod, Change, DepMods}`.
fn update_4tuple(module: &Atom, change: &Change, dep_modules: &[Atom]) -> Term {
    Term::Tuple(vec![
        atom_term("update"),
        Term::Atom(module.clone()),
        change_term(change),
        atom_list_term(dep_modules),
    ])
}

/// Build a 6-tuple update: `{update, Mod, Change, PrePurge, PostPurge, DepMods}`.
fn update_6tuple(
    module: &Atom,
    change: &Change,
    pre_purge: PurgeKind,
    post_purge: PurgeKind,
    dep_modules: &[Atom],
) -> Term {
    Term::Tuple(vec![
        atom_term("update"),
        Term::Atom(module.clone()),
        change_term(change),
        purge_kind_term(pre_purge),
        purge_kind_term(post_purge),
        atom_list_term(dep_modules),
    ])
}

/// Build a 7-tuple update: `{update, Mod, Timeout, Change, PrePurge, PostPurge, DepMods}`.
fn update_7tuple(
    module: &Atom,
    timeout: &SuspendTimeout,
    change: &Change,
    pre_purge: PurgeKind,
    post_purge: PurgeKind,
    dep_modules: &[Atom],
) -> Term {
    Term::Tuple(vec![
        atom_term("update"),
        Term::Atom(module.clone()),
        suspend_timeout_term(timeout),
        change_term(change),
        purge_kind_term(pre_purge),
        purge_kind_term(post_purge),
        atom_list_term(dep_modules),
    ])
}

/// Build a 2-tuple load_module: `{load_module, Mod}` -- all fields at defaults.
fn load_module_2tuple(module: &Atom) -> Term {
    Term::Tuple(vec![atom_term("load_module"), Term::Atom(module.clone())])
}

/// Build a 3-tuple load_module: `{load_module, Mod, DepMods}`.
fn load_module_3tuple(module: &Atom, dep_modules: &[Atom]) -> Term {
    Term::Tuple(vec![
        atom_term("load_module"),
        Term::Atom(module.clone()),
        atom_list_term(dep_modules),
    ])
}

/// Build a 2-tuple add_module: `{add_module, Mod}`.
fn add_module_2tuple(module: &Atom) -> Term {
    Term::Tuple(vec![atom_term("add_module"), Term::Atom(module.clone())])
}

/// Build a 2-tuple delete_module: `{delete_module, Mod}`.
fn delete_module_2tuple(module: &Atom) -> Term {
    Term::Tuple(vec![atom_term("delete_module"), Term::Atom(module.clone())])
}

/// Build a 2-tuple code_change: `{code_change, Targets}` (defaults to `up`).
fn code_change_2tuple(targets: &[(Atom, Term)]) -> Term {
    let target_terms = targets
        .iter()
        .map(|(m, e)| Term::Tuple(vec![Term::Atom(m.clone()), e.clone()]))
        .collect();
    Term::Tuple(vec![
        atom_term("code_change"),
        proper_list_term(target_terms),
    ])
}

/// Parse a single-instruction appup term and return the first upgrade instruction.
fn parse_single(term: Term) -> Instruction {
    let appup = from_term(wrap_in_appup(term)).expect("short-form term should parse successfully");
    appup.upgrades[0].instructions[0].clone()
}

proptest! {
    /// Short-form parse check: for each instruction kind, generate a random
    /// short-form wire term and verify `from_term` normalises it to the
    /// expected struct with defaults filled in. This is a parse-and-defaults
    /// property, not a print/re-parse round trip, and it exercises parse
    /// paths that `prop_instruction_round_trip` skips because
    /// `instruction_to_term` always emits the fully-explicit form.
    #[test]
    fn prop_short_form_parses_to_expected_defaults(
        module in arb_atom(),
        change in arb_change(),
        pre_purge in arb_purge_kind(),
        post_purge in arb_purge_kind(),
        timeout in arb_suspend_timeout(),
        dep_modules in arb_atom_vec(),
        shape in 0u8..7u8,
    ) {
        match shape {
            // --- update short forms ---

            0 => {
                // {update, Mod} -- all defaults
                let instr = parse_single(update_2tuple(&module));
                let expected = Instruction::Update(UpdateInstruction {
                    module: module.clone(),
                    mod_type: ModType::Dynamic,
                    timeout: SuspendTimeout::Default,
                    change: Change::Soft,
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: vec![],
                });
                prop_assert_eq!(&instr, &expected, "update 2-tuple mismatch");
            }

            1 => {
                // {update, Mod, supervisor}
                let instr = parse_single(update_3tuple_supervisor(&module));
                let expected = Instruction::Update(UpdateInstruction {
                    module: module.clone(),
                    mod_type: ModType::Static,
                    timeout: SuspendTimeout::Default,
                    change: Change::Advanced(Term::Nil),
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: vec![],
                });
                prop_assert_eq!(&instr, &expected, "update 3-tuple supervisor mismatch");
            }

            2 => {
                // {update, Mod, Change}
                let instr = parse_single(update_3tuple_change(&module, &change));
                let expected = Instruction::Update(UpdateInstruction {
                    module: module.clone(),
                    mod_type: ModType::Dynamic,
                    timeout: SuspendTimeout::Default,
                    change: change.clone(),
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: vec![],
                });
                prop_assert_eq!(&instr, &expected, "update 3-tuple change mismatch");
            }

            3 => {
                // {update, Mod, Change, DepMods}
                let instr = parse_single(update_4tuple(&module, &change, &dep_modules));
                let expected = Instruction::Update(UpdateInstruction {
                    module: module.clone(),
                    mod_type: ModType::Dynamic,
                    timeout: SuspendTimeout::Default,
                    change: change.clone(),
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: dep_modules.clone(),
                });
                prop_assert_eq!(&instr, &expected, "update 4-tuple mismatch");
            }

            4 => {
                // {update, Mod, Change, PrePurge, PostPurge, DepMods}
                let instr = parse_single(update_6tuple(
                    &module, &change, pre_purge, post_purge, &dep_modules,
                ));
                let expected = Instruction::Update(UpdateInstruction {
                    module: module.clone(),
                    mod_type: ModType::Dynamic,
                    timeout: SuspendTimeout::Default,
                    change: change.clone(),
                    pre_purge,
                    post_purge,
                    dep_modules: dep_modules.clone(),
                });
                prop_assert_eq!(&instr, &expected, "update 6-tuple mismatch");
            }

            5 => {
                // {update, Mod, Timeout, Change, PrePurge, PostPurge, DepMods}
                let instr = parse_single(update_7tuple(
                    &module, &timeout, &change, pre_purge, post_purge, &dep_modules,
                ));
                let expected = Instruction::Update(UpdateInstruction {
                    module: module.clone(),
                    mod_type: ModType::Dynamic,
                    timeout: timeout.clone(),
                    change: change.clone(),
                    pre_purge,
                    post_purge,
                    dep_modules: dep_modules.clone(),
                });
                prop_assert_eq!(&instr, &expected, "update 7-tuple mismatch");
            }

            _ => {
                // shape == 6: exercise load_module, add_module, delete_module,
                // code_change short forms in a single arm to stay within the
                // `shape < 7` bound without needing many extra parameters.

                // load_module 2-tuple
                let lm2 = parse_single(load_module_2tuple(&module));
                let lm2_expected = Instruction::LoadModule(LoadModuleInstruction {
                    module: module.clone(),
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: vec![],
                });
                prop_assert_eq!(&lm2, &lm2_expected, "load_module 2-tuple mismatch");

                // load_module 3-tuple
                let lm3 = parse_single(load_module_3tuple(&module, &dep_modules));
                let lm3_expected = Instruction::LoadModule(LoadModuleInstruction {
                    module: module.clone(),
                    pre_purge: PurgeKind::BrutalPurge,
                    post_purge: PurgeKind::BrutalPurge,
                    dep_modules: dep_modules.clone(),
                });
                prop_assert_eq!(&lm3, &lm3_expected, "load_module 3-tuple mismatch");

                // add_module 2-tuple
                let am2 = parse_single(add_module_2tuple(&module));
                let am2_expected = Instruction::AddModule(AddModuleInstruction {
                    module: module.clone(),
                    dep_modules: vec![],
                });
                prop_assert_eq!(&am2, &am2_expected, "add_module 2-tuple mismatch");

                // delete_module 2-tuple
                let dm2 = parse_single(delete_module_2tuple(&module));
                let dm2_expected = Instruction::DeleteModule(DeleteModuleInstruction {
                    module: module.clone(),
                    dep_modules: vec![],
                });
                prop_assert_eq!(&dm2, &dm2_expected, "delete_module 2-tuple mismatch");

                // code_change 2-tuple (defaults to CodeChangeMode::Up);
                // empty and populated target lists both pin the default
                // mode, and the populated extra is a tuple payload to keep
                // a composite term in the witness.
                let cc2 = parse_single(code_change_2tuple(&[]));
                let cc2_expected = Instruction::CodeChange {
                    mode: CodeChangeMode::Up,
                    targets: vec![],
                };
                prop_assert_eq!(&cc2, &cc2_expected, "code_change 2-tuple mismatch");

                let extra = Term::Tuple(vec![atom_term("state"), Term::SmallInteger(2)]);
                let cc2_targets = [(module.clone(), extra.clone())];
                let cc2p = parse_single(code_change_2tuple(&cc2_targets));
                let cc2p_expected = Instruction::CodeChange {
                    mode: CodeChangeMode::Up,
                    targets: vec![(module.clone(), extra)],
                };
                prop_assert_eq!(&cc2p, &cc2p_expected, "code_change 2-tuple targets mismatch");
            }
        }
    }
}
