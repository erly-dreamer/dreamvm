//! Real-fixture lowering tests over the committed `.beam` corpus, `user_drv.beam`
//! (opcode 139 bs_skip_utf8), and the factorial golden snapshot
//! (`tests/fixtures/factorial_ir.snap`).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, Instruction, ModuleAtomIndex, ModuleValue, Operand, PortableModuleTermRef, lower,
};
use dreamvm_loader::parse_beam;
use erly_symbols::Atom;

mod support;
use support::lowering::make_bif_table;

// ---------------------------------------------------------------------------
// Real fixture: all five fixtures lower without error
// ---------------------------------------------------------------------------

#[test]
fn all_five_fixtures_lower_without_error() {
    let fixtures = ["factorial", "arith", "compare", "exceptions", "guards"];
    for &name in &fixtures {
        let bytes = dreamvm_test_fixtures::fixture_bytes(name);
        let module =
            parse_beam(bytes).unwrap_or_else(|e| panic!("{name}.beam must parse cleanly: {e}"));
        lower(&module, &make_bif_table())
            .unwrap_or_else(|e| panic!("{name}.beam must lower without error: {e:?}"));
    }
}

// ---------------------------------------------------------------------------
// Real fixture: `module_info(exports)` ordering matches C BEAM
// ---------------------------------------------------------------------------

/// `erlang:get_module_info(M, exports)` must return the exported functions in
/// function-definition (code/funtab) order, NOT raw ExpT-chunk order.
///
/// OTP's `exported_from_module` (erl_bif_info.c) walks the runtime export
/// table built alongside the funtab, so the observable order is the source
/// order -- identical to `module_info(functions)` for the exported subset.
/// The on-disk ExpT chunk is in atom-index order, which is neither source
/// order nor a name sort. Echoing the chunk order diverged from C BEAM and
/// broke eunit, whose `eunit_autoexport` discovers `_test` functions in
/// `module_info(exports)` order -- so the divergence reordered (and, with a
/// `{timeout, _}` test present, silently dropped) test results.
///
/// `exceptions.beam` is a faithful oracle: its source declares
/// `raise_error/1, raise_throw/1, raise_exit/1, divide/2, raise_error_with_args/0`,
/// whose committed ExpT chunk is in a different (atom-index) order. C BEAM's
/// `exceptions:module_info(exports)` on the same bytes returns source order
/// plus the compiler-appended `module_info/{0,1}`.
#[test]
fn module_info_exports_in_funtab_order_matches_c_beam() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("exceptions");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let got: Vec<(String, u32)> = dm
        .metadata
        .exports
        .iter()
        .map(|(idx, arity)| (dm.atom(*idx).unwrap().to_string(), *arity))
        .collect();

    // The exact order C BEAM (OTP 29.0.5) returns from
    // `exceptions:module_info(exports)` against these committed bytes.
    let expected = vec![
        ("raise_error".to_string(), 1),
        ("raise_throw".to_string(), 1),
        ("raise_exit".to_string(), 1),
        ("divide".to_string(), 2),
        ("raise_error_with_args".to_string(), 0),
        ("module_info".to_string(), 0),
        ("module_info".to_string(), 1),
    ];

    assert_eq!(
        got, expected,
        "module_info(exports) must be in C-BEAM funtab order, not ExpT-chunk order"
    );
}

// ---------------------------------------------------------------------------
// Real fixture: factorial structural assertions
// ---------------------------------------------------------------------------

#[test]
fn factorial_dream_module_has_three_functions() {
    // OTP always appends module_info/0 and module_info/1.
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.functions.len(),
        3,
        "factorial module must have 3 functions (fact/1, module_info/0, module_info/1), got {:?}",
        dm.functions.iter().map(|f| f.arity).collect::<Vec<_>>()
    );
}

#[test]
fn factorial_function_ir_for_fact_1() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let fact = "fact".parse::<Atom>().unwrap();
    let fact_fn = dm
        .functions
        .iter()
        .find(|f| dm.atom(f.name) == Some(&fact) && f.arity == 1)
        .expect("must find fact/1 in FunctionIr list");

    // Entry label must be in the label_offsets map.
    assert!(
        dm.label_offsets.contains_key(&fact_fn.entry),
        "fact/1 entry label {:?} must be in label_offsets",
        fact_fn.entry
    );
}

#[test]
fn factorial_contains_is_eq_exact_for_zero_case() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm.instructions.iter().any(|i| {
        matches!(
            i,
            Instruction::IsEqExact {
                b: Operand::Literal(t),
                ..
            }
            if matches!(t.as_ref(), ModuleValue::Small(0))
        )
    });

    assert!(
        found,
        "factorial IR must contain IsEqExact with Integer(0) for the fact(0) base case"
    );
}

#[test]
fn factorial_contains_gc_bif2_for_multiplication() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::GcBif2 { .. }));
    assert!(
        found,
        "factorial IR must contain at least one GcBif2 (for * and -)"
    );
}

#[test]
fn factorial_contains_call_for_recursion() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::Call { .. }));
    assert!(
        found,
        "factorial IR must contain a Call instruction for the recursive call"
    );
}

#[test]
fn factorial_contains_return() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::Return));
    assert!(found, "factorial IR must contain Return");
}

#[test]
fn factorial_module_name_atom_is_correct() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.module_name().as_str(),
        "factorial",
        "DreamModule name must be the 'factorial' atom"
    );
}

// ---------------------------------------------------------------------------
// Golden snapshot: factorial IR matches committed snapshot
// ---------------------------------------------------------------------------
//
// The snapshot file is at tests/fixtures/factorial_ir.snap. It is generated
// by running the test with DREAMVM_UPDATE_SNAPSHOT=1 and committed. If the
// snapshot does not exist yet this test generates it.
//
// The snapshot uses atom names instead of process-wide packed indices. Names
// are the identity; registry allocation order is an implementation detail.

/// Render a `DreamModule` as a stable, process-independent snapshot string.
///
/// Renders atoms as `atom("name")` instead of module-relative loci, whose
/// image identity is deliberately process-local.
///
/// `BifRef` operands are rendered as `M:F/A` rather than the raw registry
/// index. The index shifts every time a new entry is inserted in the middle
/// of `BIF_REGISTRY`; pinning by index would invalidate the snapshot on
/// every BIF addition. The name is stable across registry layout changes.
fn stable_snapshot(dm: &DreamModule, table: &AtomTable, bifs: &BifTable) -> String {
    use dreamvm_ir::{Instruction, Label, Operand, Register};
    use std::fmt::Write as _;

    fn atom_str(idx: ModuleAtomIndex, module: &DreamModule) -> String {
        format!("atom({:?})", module.atom(idx).unwrap().as_str())
    }

    fn bif_name(bif: dreamvm_term::BifRef, bifs: &BifTable) -> String {
        // An unresolvable BifRef in the lowered IR is a real bug: the
        // dispatch loop would crash on first call. Surface it loudly at
        // snapshot time rather than silently emitting `bif#<N>` into the
        // golden file, where it would either land as the new expected
        // value (if the snapshot is regenerated) or trip the equality
        // check with a confusing diff.
        bifs.entry_view(bif).map_or_else(
            || {
                panic!(
                    "BifRef #{} not in BifTable -- corrupt IR or stale snapshot",
                    bif.index()
                )
            },
            |e| format!("{}:{}/{}", e.module, e.function, e.arity),
        )
    }

    fn operand_str(op: &Operand, module: &DreamModule, table: &AtomTable) -> String {
        match op {
            Operand::Register(Register::X(n)) => format!("X({n})"),
            Operand::Register(Register::Y(n)) => format!("Y({n})"),
            Operand::Literal(value) => {
                format!("lit({})", module_value_str(value.as_ref(), module, table))
            }
        }
    }

    fn module_value_str(value: &ModuleValue, module: &DreamModule, table: &AtomTable) -> String {
        match value {
            ModuleValue::Small(value) => value.to_string(),
            ModuleValue::Atom(atom) => atom_str(*atom, module),
            ModuleValue::Nil => "nil".to_owned(),
            ModuleValue::Image(index) => match module.literal_image.get(*index) {
                Some(PortableModuleTermRef::Etf(term)) => etf_str(term, table),
                Some(PortableModuleTermRef::LocalFun(fun)) => format!(
                    "local_fun({}:{}/{})",
                    fun.module.as_str(),
                    fun.function.as_str(),
                    fun.arity
                ),
                None => "<invalid-image-index>".to_owned(),
            },
        }
    }

    fn etf_str(term: &erly_etf::Term, _table: &AtomTable) -> String {
        match term {
            erly_etf::Term::SmallInteger(value) => value.to_string(),
            erly_etf::Term::Integer(value) => value.to_string(),
            erly_etf::Term::Float(value) => value.value().to_string(),
            erly_etf::Term::Atom(atom) => format!("atom({:?})", atom.as_str()),
            erly_etf::Term::Nil => "nil".to_owned(),
            erly_etf::Term::List { .. } => "cons(...)".to_owned(),
            erly_etf::Term::Tuple(elements) => {
                let inner: Vec<_> = elements.iter().map(|term| etf_str(term, _table)).collect();
                format!("{{{}}}", inner.join(", "))
            }
            erly_etf::Term::Binary(bytes) => format!("bin({} bytes)", bytes.len()),
            _ => "?".to_owned(),
        }
    }

    fn reg_str(r: &Register) -> String {
        match r {
            Register::X(n) => format!("X({n})"),
            Register::Y(n) => format!("Y({n})"),
        }
    }

    fn label_str(l: &Label) -> String {
        format!("L{}", l.0)
    }

    fn ext_func_str(ef: &dreamvm_ir::ExtFunc, module: &DreamModule) -> String {
        format!(
            "{}/{}/{}",
            atom_str(ef.module, module),
            atom_str(ef.function, module),
            ef.arity
        )
    }

    let mut out = String::new();

    let _ = writeln!(out, "module: {}", atom_str(dm.name, dm));
    let _ = writeln!(out, "functions ({}):", dm.functions.len());
    for f in &dm.functions {
        let _ = writeln!(
            out,
            "  {}/{} entry={}",
            atom_str(f.name, dm),
            f.arity,
            label_str(&f.entry)
        );
    }

    let _ = writeln!(out, "instructions ({}):", dm.instructions.len());
    for (i, instr) in dm.instructions.iter().enumerate() {
        let s = match instr {
            Instruction::Label { n } => format!("label L{n}"),
            Instruction::Line { index } => format!("line {index}"),
            Instruction::FuncInfo {
                module,
                function,
                arity,
            } => {
                format!(
                    "func_info {}/{}/{}",
                    atom_str(*module, dm),
                    atom_str(*function, dm),
                    arity
                )
            }
            Instruction::Return => "return".to_string(),
            Instruction::Move { src, dst } => {
                format!("move {} -> {}", operand_str(src, dm, table), reg_str(dst))
            }
            Instruction::Allocate { stack_need, live } => {
                format!("allocate stack_need={stack_need} live={live}")
            }
            Instruction::Deallocate { n } => format!("deallocate {n}"),
            Instruction::Call { arity, label } => {
                format!("call arity={arity} {}", label_str(label))
            }
            Instruction::CallOnly { arity, label } => {
                format!("call_only arity={arity} {}", label_str(label))
            }
            Instruction::CallExt { arity, dest } => {
                format!("call_ext arity={arity} {}", ext_func_str(dest, dm))
            }
            Instruction::CallExtOnly { arity, dest } => {
                format!("call_ext_only arity={arity} {}", ext_func_str(dest, dm))
            }
            Instruction::IsEqExact { fail, a, b } => {
                format!(
                    "is_eq_exact fail={} {} {}",
                    label_str(fail),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table)
                )
            }
            Instruction::IsGe { fail, a, b } => {
                format!(
                    "is_ge fail={} {} {}",
                    label_str(fail),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table)
                )
            }
            Instruction::IsInteger { fail, src } => {
                format!(
                    "is_integer fail={} {}",
                    label_str(fail),
                    operand_str(src, dm, table)
                )
            }
            Instruction::IsAtom { fail, src } => {
                format!(
                    "is_atom fail={} {}",
                    label_str(fail),
                    operand_str(src, dm, table)
                )
            }
            Instruction::GcBif2 {
                fail,
                live,
                bif,
                a,
                b,
                dst,
            } => {
                format!(
                    "gc_bif2 fail={} live={} bif={} {} {} -> {}",
                    label_str(fail),
                    live,
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::GcBif1 {
                fail,
                live,
                bif,
                a,
                dst,
            } => {
                format!(
                    "gc_bif1 fail={} live={} bif={} {} -> {}",
                    label_str(fail),
                    live,
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                format!(
                    "bif2 fail={} bif={} {} {} -> {}",
                    label_str(fail),
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::Bif1 { fail, bif, a, dst } => {
                format!(
                    "bif1 fail={} bif={} {} -> {}",
                    label_str(fail),
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::SelectVal { src, fail, cases } => {
                let cases_str: Vec<_> = cases
                    .iter()
                    .map(|(value, label)| {
                        format!(
                            "{}=>{}",
                            module_value_str(value, dm, table),
                            label_str(label)
                        )
                    })
                    .collect();
                format!(
                    "select_val {} fail={} [{}]",
                    operand_str(src, dm, table),
                    label_str(fail),
                    cases_str.join(", ")
                )
            }
            // v0.2 process-model IR variants: stringify generically; the
            // existing v0.1 lower-test corpus doesn't exercise them.
            _ => format!("{:?}", instr),
        };
        let _ = writeln!(out, "  {i:>3}: {s}");
    }

    let mut offsets: Vec<(u32, usize)> =
        dm.label_offsets.iter().map(|(l, off)| (l.0, off)).collect();
    offsets.sort();
    let _ = writeln!(out, "label_offsets ({}):", offsets.len());
    for (l, off) in offsets {
        let _ = writeln!(out, "  L{l} -> {off}");
    }

    out
}

#[test]
fn factorial_ir_matches_golden_snapshot() {
    use std::path::PathBuf;

    let table = AtomTable::default();
    let bif_table = make_bif_table();
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &bif_table).unwrap();

    let snapshot = stable_snapshot(&dm, &table, &bif_table);

    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let snap_path = fixture_dir.join("factorial_ir.snap");

    // Regeneration is opt-in via DREAMVM_UPDATE_SNAPSHOT. A missing committed
    // snapshot is a real regression (e.g. an accidental deletion), so it must
    // fail the gate rather than silently rewrite itself into a fresh pass.
    if std::env::var("DREAMVM_UPDATE_SNAPSHOT").is_ok() {
        std::fs::create_dir_all(&fixture_dir).expect("create fixtures dir");
        std::fs::write(&snap_path, &snapshot).expect("write snapshot");
        return;
    }

    let stored = std::fs::read_to_string(&snap_path).expect(
        "committed golden snapshot factorial_ir.snap is missing; \
         run with DREAMVM_UPDATE_SNAPSHOT=1 to regenerate it",
    );
    assert_eq!(
        snapshot, stored,
        "factorial IR snapshot mismatch; run with DREAMVM_UPDATE_SNAPSHOT=1 to regenerate"
    );
}

// ---------------------------------------------------------------------------
// Loader -> DreamModule.metadata integration
//
// The unit tests for `module_info_answer` (in dreamvm-interp) construct
// `ModuleMetadata` by hand, so they don't exercise the loader-side path
// that lifts `.beam` chunks (Attr, CInf, MD5, ExpT) into the lowered IR.
// If `convert_etf_to_term` mis-handled an Attr variant, or `lower()`
// dropped a field on the floor, those unit tests would not notice.
//
// This test lowers a real `.beam` fixture and verifies the metadata
// fields are populated through the loader path. Coverage is necessarily
// shape-only (factorial.erl has no `-vsn` / `-export_type` / etc.
// attributes beyond the defaults the compiler injects), but a future
// fixture with richer attributes can extend it.
// ---------------------------------------------------------------------------

#[test]
fn lower_populates_metadata_from_real_beam_fixture() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.metadata.source_identity, module.source_identity,
        "lowering must preserve exact raw BEAM identity verbatim",
    );
    assert!(matches!(
        dm.metadata.source_identity,
        dreamvm_loader::BeamSourceIdentity::RawBeam(_)
    ));

    // This pinned fixture happens to have a non-zero digest. Raw BEAM input
    // may legitimately have an all-zero digest, which lowering preserves.
    assert_ne!(
        dm.metadata.md5, [0u8; 16],
        "the pinned factorial fixture has a non-zero digest"
    );
    assert_eq!(
        dm.metadata.md5, module.md5,
        "DreamModule.metadata.md5 must equal ModuleRepr.md5 verbatim",
    );

    let synthetic = DreamModule::with_defaults(
        dm.atom_image.clone(),
        dm.name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    assert_eq!(
        synthetic.metadata.source_identity,
        dreamvm_loader::BeamSourceIdentity::Synthetic,
        "hand-built modules must not invent a raw BEAM digest",
    );

    // compile_info: every OTP-compiled module has a CInf chunk. The
    // lowered Term is whatever shape the compiler emitted -- typically
    // a list of `{Key, Value}` tuples -- so we don't pin the value, but
    // it must NOT be None (which would indicate the loader's chunk-decode
    // bailed silently) and it must NOT be `Nil` (an empty proplist is
    // an OTP-faithful answer for a stripped `.beam`, which our fixture
    // is not).
    let compile = dm
        .metadata
        .compile
        .as_ref()
        .expect("real .beam fixtures must populate metadata.compile from CInf");
    assert!(
        !matches!(
            dm.literal_image.get(*compile),
            Some(PortableModuleTermRef::Etf(erly_etf::Term::Nil))
        ),
        "factorial.beam is not stripped; metadata.compile must be a non-empty list",
    );

    // exports: at least the auto-generated `module_info/{0,1}` plus
    // any user-exported functions. factorial.erl exports `fact/1`,
    // making the chunk-order list [fact/1, module_info/0, module_info/1]
    // (the compiler appends auto-generated exports last).
    let exports = &dm.metadata.exports;
    assert!(
        exports.len() >= 3,
        "factorial.beam must expose at least 3 exports (fact/1 + \
         module_info/{{0,1}}); got {}",
        exports.len()
    );
    let names: Vec<&str> = exports
        .iter()
        .map(|(name, _)| dm.atom(*name).unwrap().as_str())
        .collect();
    assert!(
        names.contains(&"fact"),
        "exports must include the user-defined fact/1: {names:?}"
    );
    assert!(
        names.iter().filter(|n| **n == "module_info").count() == 2,
        "exports must include module_info/0 + module_info/1: {names:?}"
    );

    let lowered_imports: Vec<_> = dm
        .imports
        .iter()
        .map(|(module, function, arity)| {
            (
                dm.atom(*module).unwrap().as_str(),
                dm.atom(*function).unwrap().as_str(),
                *arity,
            )
        })
        .collect();
    let source_imports: Vec<_> = module
        .imports
        .iter()
        .map(|import| (import.module.as_str(), import.name.as_str(), import.arity))
        .collect();
    assert_eq!(
        lowered_imports, source_imports,
        "lowering must preserve every ImpT entry in chunk order"
    );

    // attributes: the OTP compiler always injects an empty `[]` here
    // for modules without user-declared `-vsn`/`-deprecated`/etc. So
    // for factorial.erl we expect Some(Nil). If the loader dropped the
    // chunk, we'd see None; if a future iteration of the .erl source
    // adds attributes, this assertion can be tightened.
    assert!(
        dm.metadata.attributes.is_some(),
        "metadata.attributes must be Some (chunk present) for an OTP-compiled module",
    );
}

#[test]
fn real_fixture_has_canonical_function_ranges_and_resolved_targets() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).expect("factorial fixture parses");
    let lowered = lower(&module, &make_bif_table()).expect("factorial fixture lowers");

    let ranges: Vec<_> = lowered
        .function_instruction_ranges()
        .map(|function_range| function_range.instructions)
        .collect();
    assert_eq!(ranges, [3..19, 22..25, 28..32]);

    for function_range in lowered.function_instruction_ranges() {
        let entry = lowered
            .label_offsets
            .get(&function_range.function.entry)
            .copied()
            .expect("function entry resolves");
        assert_eq!(function_range.instructions.start, entry);
        assert!(function_range.instructions.start < function_range.instructions.end);
        assert!(function_range.instructions.end <= lowered.instructions.len());
        assert!(matches!(
            lowered.instructions[function_range.instructions.start],
            Instruction::Label { n } if n == function_range.function.entry.0
        ));
    }

    for instruction in &lowered.instructions {
        instruction.visit_label_targets(&mut |target| {
            let offset = lowered
                .label_offsets
                .get(&target)
                .copied()
                .expect("every semantic target resolves in a real module");
            assert!(matches!(
                lowered.instructions.get(offset),
                Some(Instruction::Label { n }) if *n == target.0
            ));
        });
    }
}

// ---------------------------------------------------------------------------
// user_drv.beam lowers without error (bs_skip_utf8 / opcode 139)
//
// user_drv is a kernel stdlib module that uses bs_skip_utf8 (genop.tab:139)
// to scan user input for UTF-8 sequences. Interactive Erlang and Elixir paths
// load this module, so the lowerer must support its opcode set.
//
// Discovery follows `DREAM_OTP_ROOT`, then `erl` on `PATH`. The test skips
// when no reference installation is available; release preflight verifies the
// selected version.
// ---------------------------------------------------------------------------

#[test]
fn user_drv_beam_lowers_without_error() {
    let Some(beam_path) = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()
        .and_then(|otp| otp.app_ebin("kernel").ok())
        .map(|ebin| ebin.join("user_drv.beam"))
        .filter(|path| path.is_file())
    else {
        eprintln!("SKIP: reference OTP kernel application does not contain user_drv.beam");
        return;
    };

    let bytes = std::fs::read(&beam_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", beam_path.display()));

    let bif_table = BifTable::new();

    let module =
        parse_beam(&bytes).unwrap_or_else(|e| panic!("user_drv.beam must parse cleanly: {e}"));
    lower(&module, &bif_table).unwrap_or_else(|e| {
        panic!("user_drv.beam must lower without error (opcode 139 bs_skip_utf8): {e:?}")
    });
}
