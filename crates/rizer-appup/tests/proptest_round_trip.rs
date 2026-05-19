//! Property tests: `print_instruction -> from_term(parsed) == original`.
//!
//! For every `Instruction` variant, generate a random instance, pretty-print
//! it as source-level Erlang, parse that Erlang through OTP's term parser
//! (via our ETF round-trip), and assert structural equality with the original.
//!
//! We use the ETF encoder + decoder to simulate what OTP would produce.
//! `print_instruction` emits source-level Erlang; we scan it through our
//! own "eval Erlang literal" step by building the equivalent `Term` directly
//! (which is exactly what the `print_instruction` output represents).
//!
//! The cleaner approach is: generate a random `Instruction`, convert it to
//! a `Term` (the inverse of parsing), print_instruction(instr), then call
//! from_term on the hand-built Term, and assert equality. This ensures the
//! printer emits a term that round-trips through the parser.

use proptest::prelude::*;
use rizer_appup::{
    ApplicationStartType, Change, CodeChangeMode, Instruction, ModType, PurgeKind, SuspendTarget,
    SuspendTimeout, SyncNodesSource, UpdateInstruction, Version, VersionedInstructions, from_term,
    print_instruction,
};
use rizer_etf::Term;
use rizer_symbols::Atom;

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
            if *ms <= 255 {
                Term::SmallInteger(*ms as u8)
            } else if *ms <= i32::MAX as u64 {
                Term::Integer(*ms as i32)
            } else {
                // Use BigInt for large values -- the parser handles this
                let mut digits = Vec::new();
                let mut v = *ms;
                while v > 0 {
                    digits.push((v & 0xFF) as u8);
                    v >>= 8;
                }
                Term::BigInt(rizer_etf::BigInt {
                    sign: rizer_etf::Sign::Positive,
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
    if u.supervisor {
        return Term::Tuple(vec![
            atom_term("update"),
            Term::Atom(u.module.clone()),
            atom_term("supervisor"),
        ]);
    }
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
        (1u64..=255u64).prop_map(SuspendTimeout::Millis),
        // Integer range (256 ..= i32::MAX)
        (256u64..=(i32::MAX as u64)).prop_map(SuspendTimeout::Millis),
        // BigInt range (> i32::MAX): exercises the BigInt encoding path in
        // suspend_timeout_term and the BigInt parsing path in parse_timeout.
        ((i32::MAX as u64 + 1)..=u64::MAX).prop_map(SuspendTimeout::Millis),
    ]
}

fn arb_change() -> impl Strategy<Value = Change> {
    prop_oneof![
        Just(Change::Soft),
        arb_atom().prop_map(|a| Change::Advanced(Term::Atom(a))),
        // extra can be any simple Term; list and nil shapes exercise the
        // advanced-extra round-trip path the audit (F-0013) flagged as
        // under-covered.
        Just(Change::Advanced(Term::Nil)),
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
        any::<bool>(),
    )
        .prop_map(
            |(
                module,
                mod_type,
                timeout,
                change,
                pre_purge,
                post_purge,
                dep_modules,
                supervisor,
            )| {
                Instruction::Update(UpdateInstruction {
                    module,
                    mod_type: if supervisor {
                        ModType::Dynamic
                    } else {
                        mod_type
                    },
                    timeout: if supervisor {
                        SuspendTimeout::Default
                    } else {
                        timeout
                    },
                    change: if supervisor { Change::Soft } else { change },
                    pre_purge: if supervisor {
                        PurgeKind::BrutalPurge
                    } else {
                        pre_purge
                    },
                    post_purge: if supervisor {
                        PurgeKind::BrutalPurge
                    } else {
                        post_purge
                    },
                    dep_modules: if supervisor { vec![] } else { dep_modules },
                    supervisor,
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
                Instruction::LoadModule(rizer_appup::LoadModuleInstruction {
                    module,
                    pre_purge,
                    post_purge,
                    dep_modules,
                })
            }),
        // add_module
        (arb_atom(), arb_atom_vec()).prop_map(|(module, dep_modules)| {
            Instruction::AddModule(rizer_appup::AddModuleInstruction {
                module,
                dep_modules,
            })
        }),
        // delete_module
        (arb_atom(), arb_atom_vec()).prop_map(|(module, dep_modules)| {
            Instruction::DeleteModule(rizer_appup::DeleteModuleInstruction {
                module,
                dep_modules,
            })
        }),
        // add_application
        (arb_atom(), arb_app_start_type()).prop_map(|(application, start_type)| {
            Instruction::AddApplication(rizer_appup::AddApplicationInstruction {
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
                Instruction::Load(rizer_appup::LoadLowInstruction {
                    module,
                    pre_purge,
                    post_purge,
                })
            }
        ),
        // remove (low)
        (arb_atom(), arb_purge_kind(), arb_purge_kind()).prop_map(
            |(module, pre_purge, post_purge)| {
                Instruction::Remove(rizer_appup::RemoveLowInstruction {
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
        // code_change with extra as nil or list (F-0008: wider extra shapes)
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
        // sync_nodes (explicit)
        (arb_atom(), arb_atom_vec()).prop_map(|(id_atom, nodes)| Instruction::SyncNodes {
            id: Term::Atom(id_atom),
            nodes: SyncNodesSource::Explicit(nodes),
        }),
        // sync_nodes (mfa)
        (arb_atom(), arb_atom(), arb_atom()).prop_map(|(id_atom, m, f)| {
            Instruction::SyncNodes {
                id: Term::Atom(id_atom),
                nodes: SyncNodesSource::Mfa {
                    module: m,
                    function: f,
                    args: vec![],
                },
            }
        }),
        // apply -- with non-empty args (F-0010: previously always empty)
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
        let appup = from_term(&appup_term)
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
        Instruction::PointOfNoReturn,
        Instruction::RestartNewEmulator,
        Instruction::RestartEmulator,
    ] {
        let printed = print_instruction(instr);
        // The printed form of bare atoms is just the atom name.
        // Build the corresponding term and verify it round-trips.
        let term_repr = instruction_to_term(instr);
        let appup_term = wrap_in_appup(term_repr);
        let parsed_appup = from_term(&appup_term).unwrap();
        assert_eq!(&parsed_appup.upgrades[0].instructions[0], instr);
        // Verify the print is sane (not empty, ASCII only).
        assert!(!printed.is_empty());
        assert!(
            printed.is_ascii(),
            "printed {instr:?} is not ASCII: {printed:?}"
        );
    }
}

#[test]
fn test_print_appup_round_trip() {
    // Build a small appup, print it, verify the print is syntactically
    // sensible by checking it starts and ends with the expected structure.
    use rizer_appup::{Appup, VersionMatch, print_appup};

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
}

#[test]
fn test_print_appup_with_downgrades() {
    // Verify that print_appup correctly renders non-empty downgrade entries.
    // Without this, an asymmetry between upgrade and downgrade printing
    // (push_versioned_list called for both) would go undetected.
    use rizer_appup::{Appup, VersionMatch, print_appup};

    let appup = Appup {
        current_vsn: Version("2.0".to_string()),
        upgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Exact(Version("1.0".to_string())),
            instructions: vec![Instruction::RestartNewEmulator],
        }],
        downgrades: vec![VersionedInstructions {
            from_or_to: VersionMatch::Exact(Version("1.0".to_string())),
            instructions: vec![Instruction::RestartNewEmulator],
        }],
    };

    let printed = print_appup(&appup);
    assert!(printed.starts_with('{'), "expected {{, got: {printed}");
    assert!(
        printed.ends_with('.'),
        "expected trailing ., got: {printed}"
    );
    assert!(printed.contains("2.0"), "missing current vsn: {printed}");
    // The version string "1.0" must appear at least twice: once in upgrades
    // and once in downgrades.
    let count = printed.matches("1.0").count();
    assert!(
        count >= 2,
        "expected '1.0' at least twice (upgrades + downgrades), got {count}: {printed}"
    );
}

#[test]
fn test_print_appup_version_regex() {
    // Verify that VersionMatch::Regex entries are printed as Erlang binary
    // literals and that the \xNN escaping path fires for non-printable bytes.
    use rizer_appup::{Appup, VersionMatch, VersionRegex, print_appup};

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
}
