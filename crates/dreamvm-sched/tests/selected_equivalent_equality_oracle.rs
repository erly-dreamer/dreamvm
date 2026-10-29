#![cfg(feature = "beam")]

//! Real-BEAM differential for selected equality and arithmetic-order guards.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;

use dreamvm_sched::Scheduler;

use dreamvm_sched::{RunResult, SchedulerExitReason};

use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "compare";
const SITE_FIXTURE: &str = "comparison_bif_sites";

const DRIVE_BUDGET: usize = 100_000;

fn lower_fixture(name: &str) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .unwrap_or_else(|error| panic!("parse {name}.beam: {error:?}"));
    lower(&repr, &BifTable::new()).unwrap_or_else(|error| panic!("lower {name}: {error:?}"))
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is a valid atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let module = lower_fixture(FIXTURE);
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact compare owner");
    (scheduler, owner)
}

fn etf_float(value: f64) -> EtfTerm {
    EtfTerm::Float(erly_etf::EtfFloat::try_from(value).expect("finite comparison float"))
}

fn cases() -> Vec<(&'static str, Vec<EtfTerm>, bool)> {
    let atom_a = || EtfTerm::Atom(Atom::known("a"));
    let operator = |name: &'static [u8]| {
        EtfTerm::Atom(Atom::from_utf8(name).expect("comparison operator is a valid atom"))
    };
    vec![
        ("eq", vec![EtfTerm::Integer(1), etf_float(1.0)], true),
        ("neq", vec![EtfTerm::Integer(1), etf_float(1.0)], false),
        ("exact_eq", vec![EtfTerm::Integer(1), etf_float(1.0)], false),
        ("exact_neq", vec![EtfTerm::Integer(1), etf_float(1.0)], true),
        ("gt", vec![EtfTerm::Integer(2), EtfTerm::Integer(1)], true),
        ("le", vec![EtfTerm::Integer(1), EtfTerm::Integer(1)], true),
        (
            "eq",
            vec![
                EtfTerm::Tuple(vec![
                    EtfTerm::Integer(1),
                    EtfTerm::List {
                        elements: vec![EtfTerm::Integer(1)],
                        tail: Box::new(EtfTerm::Nil),
                    },
                ]),
                EtfTerm::Tuple(vec![
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                    EtfTerm::List {
                        elements: vec![EtfTerm::Float(
                            erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                        )],
                        tail: Box::new(EtfTerm::Nil),
                    },
                ]),
            ],
            true,
        ),
        (
            "eq",
            vec![
                EtfTerm::Map(vec![(EtfTerm::Integer(1), EtfTerm::Integer(1))]),
                EtfTerm::Map(vec![(
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                )]),
            ],
            false,
        ),
        (
            "eq",
            vec![
                EtfTerm::Map(vec![(atom_a(), EtfTerm::Integer(1))]),
                EtfTerm::Map(vec![(
                    atom_a(),
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                )]),
            ],
            true,
        ),
        ("ge", vec![EtfTerm::Integer(1), etf_float(1.0)], true),
        ("lt", vec![EtfTerm::Integer(1), etf_float(1.5)], true),
        (
            "ge",
            vec![
                EtfTerm::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Positive,
                    digits: vec![1, 0, 0, 0, 0, 0, 32],
                }),
                EtfTerm::Float(
                    erly_etf::EtfFloat::try_from(9_007_199_254_740_992.0)
                        .expect("finite comparison float"),
                ),
            ],
            true,
        ),
        (
            "lt",
            vec![
                EtfTerm::Integer(-2),
                EtfTerm::Float(
                    erly_etf::EtfFloat::try_from(-1.5).expect("finite comparison float"),
                ),
            ],
            true,
        ),
        (
            "lt",
            vec![
                EtfTerm::Tuple(vec![
                    EtfTerm::Integer(1),
                    EtfTerm::List {
                        elements: vec![EtfTerm::Integer(1)],
                        tail: Box::new(EtfTerm::Nil),
                    },
                ]),
                EtfTerm::Tuple(vec![
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                    EtfTerm::List {
                        elements: vec![EtfTerm::Integer(2)],
                        tail: Box::new(EtfTerm::Nil),
                    },
                ]),
            ],
            true,
        ),
        (
            "lt",
            vec![
                EtfTerm::Map(vec![(EtfTerm::Integer(1), EtfTerm::Integer(1))]),
                EtfTerm::Map(vec![(
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                    EtfTerm::Integer(1),
                )]),
            ],
            true,
        ),
        (
            "ge",
            vec![
                EtfTerm::Map(vec![(atom_a(), EtfTerm::Integer(1))]),
                EtfTerm::Map(vec![(
                    atom_a(),
                    EtfTerm::Float(
                        erly_etf::EtfFloat::try_from(1.0).expect("finite comparison float"),
                    ),
                )]),
            ],
            true,
        ),
        (
            "apply_compare",
            vec![operator(b"=="), EtfTerm::Integer(1), etf_float(1.0)],
            true,
        ),
        ("nested_hybrid_eq", vec![], true),
        ("nested_hybrid_exact_eq", vec![], false),
        ("nested_hybrid_order", vec![], true),
        ("max_numeric_first", vec![], true),
        ("min_numeric_first", vec![], true),
        ("max_nested_hybrid_first", vec![], true),
        ("min_nested_hybrid_first", vec![], true),
        ("capture_same_identity", vec![], true),
        ("capture_numeric_equal", vec![], true),
        ("capture_numeric_exact", vec![], false),
        ("capture_unequal", vec![], false),
        ("capture_distinct_identity", vec![], false),
    ]
}

#[test]
fn committed_comparison_fixtures_retain_every_native_dispatch_site() {
    let compare = lower_fixture(FIXTURE);
    assert!(
        function_body(&compare, "eq", 2)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Bif2 { .. }))
    );
    assert!(
        function_body(&compare, "apply_compare", 3)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::ApplyLast { arity: 2, .. }))
    );
    assert!(
        function_body(&compare, "apply_compare_nontail", 3)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Apply { arity: 2 }))
    );

    let sites = lower_fixture(SITE_FIXTURE);
    assert!(
        function_body(&sites, "bif_eq", 2)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Bif2 { .. }))
    );
    assert!(
        function_body(&sites, "gc_bif_eq", 2)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::GcBif2 { .. }))
    );
    assert!(
        function_body(&sites, "call_ext_eq", 2)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::CallExtOnly { arity: 2, .. }))
    );
}

#[derive(Default)]
struct BoolVisitor(Option<bool>);

impl OwnedTermVisitor for BoolVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let OwnedTermVisitEvent::Atom(atom) = event else {
            return Err("compare result is not an atom");
        };
        let value = match atom.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("compare result is not boolean"),
        };
        if self.0.replace(value).is_some() {
            return Err("compare result contains multiple values");
        }
        Ok(())
    }
}

fn decode_bool(value: OwnedTerm) -> bool {
    let mut visitor = BoolVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected compare result has one boolean atom"));
    visitor.0.expect("selected compare result visits one atom")
}

fn run_selected_bool(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: Vec<EtfTerm>,
) -> bool {
    decode_bool(run_selected_value(scheduler, owner, function, args))
}

fn run_selected_value(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: Vec<EtfTerm>,
) -> OwnedTerm {
    let function_atom = scheduler
        .atom_table()
        .intern(function)
        .expect("intern compare function");
    let prepared = scheduler
        .prepare_selected_direct_entry(function_atom, &args)
        .expect("prepare comparison arguments in the destination VM");
    let entry = scheduler.spawn_activated_module(Arc::clone(owner), prepared, SpawnOpts::default());
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return value;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected compare fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected compare fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected compare fixture")
            }
            _ => {}
        }
    }
    panic!("selected compare fixture exceeded its scheduler budget")
}

#[test]
fn selected_compare_fixture_matches_beam_equivalent_equality() {
    let (mut scheduler, owner) = scenario();
    for (function, args, expected) in cases() {
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, function, args),
            expected,
            "selected compare:{function}/2 result",
        );
    }

    let module = lower_fixture(SITE_FIXTURE);
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate selected comparison dispatch-site owner");
    for function in ["bif_eq", "gc_bif_eq", "call_ext_eq"] {
        assert!(run_selected_bool(
            &mut scheduler,
            &owner,
            function,
            vec![EtfTerm::Integer(1), etf_float(1.0)],
        ));
    }
}

#[test]
fn selected_exact_dispatch_sites_preserve_both_results_past_the_old_bound() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let owner = scheduler
        .activate_portable_module(Arc::new(lower_fixture(SITE_FIXTURE)))
        .unwrap();
    for (function, negate) in [
        ("bif_exact_eq", false),
        ("gc_bif_exact_eq", false),
        ("call_ext_exact_eq", false),
        ("bif_exact_ne", true),
        ("gc_bif_exact_ne", true),
        ("call_ext_exact_ne", true),
        ("exact_guard", false),
        ("exact_ne_guard", true),
    ] {
        let equal = EtfTerm::Tuple(vec![EtfTerm::Integer(1); 8_192]);
        let mut unequal = vec![EtfTerm::Integer(1); 8_192];
        *unequal.last_mut().unwrap() = EtfTerm::Integer(2);
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![equal.clone(), equal.clone()]
            ),
            !negate,
            "{function}: equal"
        );
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![equal, EtfTerm::Tuple(unequal)]
            ),
            negate,
            "{function}: late unequal"
        );
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![EtfTerm::Integer(1), etf_float(1.0)]
            ),
            negate,
            "{function}: exact numeric types"
        );
    }
}

#[test]
fn selected_equivalent_sites_compare_numeric_children_past_the_old_bound() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let owner = scheduler
        .activate_portable_module(Arc::new(lower_fixture(SITE_FIXTURE)))
        .unwrap();
    for (function, negate) in [
        ("bif_eq", false),
        ("gc_bif_eq", false),
        ("call_ext_eq", false),
        ("bif_ne", true),
        ("gc_bif_ne", true),
        ("call_ext_ne", true),
        ("equivalent_guard", false),
        ("equivalent_ne_guard", true),
    ] {
        let integer = EtfTerm::Tuple(vec![EtfTerm::Integer(1); 8_192]);
        let float = EtfTerm::Tuple(vec![etf_float(1.0); 8_192]);
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![integer.clone(), float]
            ),
            !negate,
            "{function}: loose equal"
        );
        let mut unequal = vec![etf_float(1.0); 8_192];
        *unequal.last_mut().unwrap() = etf_float(2.0);
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![integer, EtfTerm::Tuple(unequal)]
            ),
            negate,
            "{function}: late unequal"
        );
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![
                    EtfTerm::Map(vec![(EtfTerm::Integer(1), EtfTerm::Integer(1))]),
                    EtfTerm::Map(vec![(etf_float(1.0), etf_float(1.0))])
                ]
            ),
            negate,
            "{function}: numeric map keys remain exact"
        );
        let nested_key = |value| EtfTerm::Map(vec![(EtfTerm::Atom(Atom::known("a")), value)]);
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &owner,
                function,
                vec![
                    EtfTerm::Map(vec![(nested_key(EtfTerm::Integer(1)), EtfTerm::Integer(1))]),
                    EtfTerm::Map(vec![(nested_key(etf_float(1.0)), etf_float(1.0))]),
                ]
            ),
            negate,
            "{function}: a map used as key retains exact values"
        );
    }
}

#[test]
fn equivalent_guards_compare_real_compound_literal_operands_and_negations() {
    let module = lower_fixture(SITE_FIXTURE);
    for function in [
        "literal_right_equivalent_guard",
        "literal_left_equivalent_guard",
        "literal_right_equivalent_ne_guard",
        "literal_left_equivalent_ne_guard",
    ] {
        assert!(
            function_body(&module, function, 1)
                .iter()
                .any(|instruction| matches!(
                    instruction,
                    Instruction::IsEq {
                        a: dreamvm_ir::Operand::Literal(_),
                        ..
                    } | Instruction::IsEq {
                        b: dreamvm_ir::Operand::Literal(_),
                        ..
                    } | Instruction::IsNe {
                        a: dreamvm_ir::Operand::Literal(_),
                        ..
                    } | Instruction::IsNe {
                        b: dreamvm_ir::Operand::Literal(_),
                        ..
                    }
                )),
            "{function}: actual compound literal operand"
        );
    }
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let literal = |last| {
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("literal_marker")),
            EtfTerm::Map(
                (0..40)
                    .map(|index| {
                        (
                            EtfTerm::Integer(index),
                            EtfTerm::Map(vec![(
                                EtfTerm::Atom(Atom::known("inner")),
                                etf_float(if index == 39 { last } else { index as f64 }),
                            )]),
                        )
                    })
                    .collect(),
            ),
        ])
    };
    for (function, negate) in [
        ("literal_right_equivalent_guard", false),
        ("literal_left_equivalent_guard", false),
        ("literal_right_equivalent_ne_guard", true),
        ("literal_left_equivalent_ne_guard", true),
    ] {
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, function, vec![literal(39.0)]),
            !negate
        );
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, function, vec![literal(-1.0)]),
            negate
        );
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, function, vec![EtfTerm::Nil]),
            negate
        );
    }
}

#[test]
fn exact_guards_compare_real_compound_literal_operands_in_both_positions() {
    let module = lower_fixture(SITE_FIXTURE);
    for function in ["literal_right_exact_guard", "literal_left_exact_guard"] {
        assert!(
            function_body(&module, function, 1)
                .iter()
                .any(|instruction| matches!(
                    instruction,
                    Instruction::IsEqExact {
                        a: dreamvm_ir::Operand::Literal(_),
                        ..
                    } | Instruction::IsEqExact {
                        b: dreamvm_ir::Operand::Literal(_),
                        ..
                    }
                )),
            "{function} must retain a literal at the exact comparison site"
        );
    }
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let literal = |last| {
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("literal_marker")),
            EtfTerm::Map(
                (0..40)
                    .map(|index| {
                        (
                            EtfTerm::Integer(index),
                            EtfTerm::Map(vec![(
                                EtfTerm::Atom(Atom::known("inner")),
                                EtfTerm::Integer(if index == 39 { last } else { index }),
                            )]),
                        )
                    })
                    .collect(),
            ),
        ])
    };
    for function in ["literal_right_exact_guard", "literal_left_exact_guard"] {
        assert!(run_selected_bool(
            &mut scheduler,
            &owner,
            function,
            vec![literal(39)]
        ));
        assert!(!run_selected_bool(
            &mut scheduler,
            &owner,
            function,
            vec![literal(-1)]
        ));
        assert!(!run_selected_bool(
            &mut scheduler,
            &owner,
            function,
            vec![EtfTerm::Nil]
        ));
    }
}

#[test]
fn equality_dynamic_apply_uses_the_same_result_for_tail_and_nontail_sites() {
    struct ContinuedVisitor(Vec<String>);
    impl OwnedTermVisitor for ContinuedVisitor {
        type Error = &'static str;
        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            match event {
                OwnedTermVisitEvent::BeginTuple { arity: 2 } | OwnedTermVisitEvent::End => Ok(()),
                OwnedTermVisitEvent::Atom(atom) => {
                    self.0.push(atom.as_str().to_owned());
                    Ok(())
                }
                _ => Err("dynamic apply has its boolean and continuation marker"),
            }
        }
    }
    let (mut scheduler, owner) = scenario();
    for (operator, expected, loose) in [
        (b"=:=".as_slice(), true, false),
        (b"=/=".as_slice(), false, false),
        (b"==".as_slice(), true, true),
        (b"/=".as_slice(), false, true),
        (b"<".as_slice(), false, true),
        (b">".as_slice(), false, true),
        (b"=<".as_slice(), true, true),
        (b">=".as_slice(), true, true),
    ] {
        let value = EtfTerm::Tuple(vec![EtfTerm::Integer(1); 8_192]);
        let args = vec![
            EtfTerm::Atom(Atom::from_utf8(operator).unwrap()),
            value.clone(),
            if loose {
                EtfTerm::Tuple(vec![etf_float(1.0); 8_192])
            } else {
                value
            },
        ];
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, "apply_compare", args.clone()),
            expected
        );
        let result = run_selected_value(&mut scheduler, &owner, "apply_compare_nontail", args);
        let mut visitor = ContinuedVisitor(Vec::new());
        result
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|_| panic!("the apply fixture returns a proper boolean list"));
        assert_eq!(visitor.0, [expected.to_string(), "continued".to_owned()]);
    }
}

#[test]
fn selected_numeric_equality_preserves_small_float_precision() {
    // OTP 29.0.5 returns {false,false}, {true,false}, {false,false},
    // {true,false} for the equivalent/exact comparisons below.
    let (mut scheduler, owner) = scenario();
    for (integer, float, equivalent) in [
        (9_007_199_254_740_993_i64, 9_007_199_254_740_992.0, false),
        (9_007_199_254_740_992, 9_007_199_254_740_992.0, true),
        (-9_007_199_254_740_993, -9_007_199_254_740_992.0, false),
        (-9_007_199_254_740_992, -9_007_199_254_740_992.0, true),
    ] {
        let integer = EtfTerm::BigInt(erly_etf::BigInt {
            sign: if integer < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits: integer.unsigned_abs().to_le_bytes().to_vec(),
        });
        let arguments = vec![integer, etf_float(float)];
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, "eq", arguments.clone()),
            equivalent,
        );
        assert!(!run_selected_bool(
            &mut scheduler,
            &owner,
            "exact_eq",
            arguments
        ));
    }
}

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let site_fixture = dreamvm_test_fixtures::fixture_path(SITE_FIXTURE);
    let site_fixture_stem = site_fixture.with_extension("");
    let eval = format!(
        "{{module,compare}} = code:load_abs(\"{}\"), \
         {{module,comparison_bif_sites}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [[ \
          compare:eq(1,1.0), compare:neq(1,1.0), compare:exact_eq(1,1.0), \
          compare:exact_neq(1,1.0), compare:gt(2,1), compare:le(1,1), \
          compare:eq({{1,[1]}},{{1.0,[1.0]}}), \
          compare:eq(#{{1=>1}},#{{1.0=>1.0}}), \
          compare:eq(#{{a=>1}},#{{a=>1.0}}), \
          compare:ge(1,1.0), compare:lt(1,1.5), \
          compare:ge(9007199254740993,9007199254740992.0), \
          compare:lt(-2,-1.5), \
          compare:lt({{1,[1]}},{{1.0,[2]}}), \
          compare:lt(#{{1=>1}},#{{1.0=>1}}), \
          compare:ge(#{{a=>1}},#{{a=>1.0}}), \
          compare:apply_compare('==',1,1.0), compare:nested_hybrid_eq(), \
          compare:nested_hybrid_exact_eq(), compare:nested_hybrid_order(), \
          compare:max_numeric_first(), compare:min_numeric_first(), \
          compare:max_nested_hybrid_first(), compare:min_nested_hybrid_first(), \
          compare:capture_same_identity(), compare:capture_numeric_equal(), \
          compare:capture_numeric_exact(), compare:capture_unequal(), \
          compare:capture_distinct_identity()]]), \
         io:format(\"~0p~n\", [{{comparison_bif_sites:bif_eq(1,1.0), \
          comparison_bif_sites:gc_bif_eq(1,1.0), \
          comparison_bif_sites:call_ext_eq(1,1.0)}}]), \
         A=lists:duplicate(8192,1), B=lists:duplicate(8192,1), \
         io:format(\"~0p~n\", [[ \
          comparison_bif_sites:bif_exact_eq(A,B), \
          comparison_bif_sites:gc_bif_exact_eq(A,B), \
          comparison_bif_sites:call_ext_exact_eq(A,B), \
          comparison_bif_sites:bif_exact_ne(A,B), \
          comparison_bif_sites:gc_bif_exact_ne(A,B), \
          comparison_bif_sites:call_ext_exact_ne(A,B), \
          comparison_bif_sites:exact_guard(A,B), \
          comparison_bif_sites:exact_ne_guard(A,B), \
          compare:apply_compare('=:=',A,B), \
          compare:apply_compare_nontail('=:=',A,B)]]), \
         L={{literal_marker,maps:from_list([{{I,#{{inner=>I}}}} || I<-lists:seq(0,39)])}}, \
         io:format(\"~0p~n\", [{{comparison_bif_sites:literal_right_exact_guard(L), \
          comparison_bif_sites:literal_left_exact_guard(L), \
          comparison_bif_sites:literal_right_exact_guard([])}}]), \
         C=list_to_tuple(A), D=list_to_tuple(lists:duplicate(8192,1.0)), \
         io:format(\"~0p~n\", [[ \
          comparison_bif_sites:bif_eq(C,D), comparison_bif_sites:gc_bif_eq(C,D), \
          comparison_bif_sites:call_ext_eq(C,D), comparison_bif_sites:bif_ne(C,D), \
          comparison_bif_sites:gc_bif_ne(C,D), comparison_bif_sites:call_ext_ne(C,D), \
          comparison_bif_sites:equivalent_guard(C,D), comparison_bif_sites:equivalent_ne_guard(C,D), \
          compare:apply_compare('==',C,D), compare:apply_compare('/=',C,D), \
          compare:apply_compare_nontail('==',C,D), compare:apply_compare_nontail('/=',C,D)]]), \
         LF={{literal_marker,maps:from_list([{{I,#{{inner=>float(I)}}}} || I<-lists:seq(0,39)])}}, \
         io:format(\"~0p~n\", [[ \
          comparison_bif_sites:literal_right_equivalent_guard(LF), \
          comparison_bif_sites:literal_left_equivalent_guard(LF), \
          comparison_bif_sites:literal_right_equivalent_ne_guard(LF), \
          comparison_bif_sites:literal_left_equivalent_ne_guard(LF), \
          comparison_bif_sites:literal_right_equivalent_guard([]), \
          comparison_bif_sites:literal_left_equivalent_ne_guard([])]]), \
         io:format(\"~0p~n\", [comparison_bif_sites:equivalent_guard( \
          #{{#{{a=>1}}=>1}},#{{#{{a=>1.0}}=>1.0}})]), halt().",
        fixture_stem.display(),
        site_fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP compare oracle");
    assert!(
        output.status.success(),
        "OTP compare oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn compare_cases_match_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; compare oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "[true,false,false,true,true,true,true,false,true,true,true,true,true,true,true,true,true,true,false,true,true,true,true,true,true,true,false,false,false]\n{true,true,true}\n[true,true,true,false,false,false,true,false,true,{true,continued}]\n{true,true,false}\n[true,true,true,false,false,false,true,false,true,false,{true,continued},{false,continued}]\n[true,true,false,false,false,true]\nfalse\n"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn selected_relation_sites_use_no_rooted_engine_or_traversal_reductions() {
    fn measure(
        scheduler: &mut Scheduler,
        owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        function: &str,
        width: usize,
        expected: bool,
        ordering: bool,
    ) -> (
        u64,
        usize,
        dreamvm_term::storage_access_observation::StorageAccessCounts,
    ) {
        let function_atom = scheduler.atom_table().intern(function).unwrap();
        let operand = EtfTerm::Tuple(vec![EtfTerm::Integer(1); width]);
        let prepared = scheduler
            .prepare_selected_direct_entry(function_atom, &[operand.clone(), operand])
            .unwrap();
        // Both sizes start with room for the imported operands and call frame.
        // A collection would measure its live-word debit instead of equality.
        let entry = scheduler.spawn_activated_module(
            Arc::clone(owner),
            prepared,
            SpawnOpts {
                min_heap_size: Some(65_536),
                ..SpawnOpts::default()
            },
        );
        // Admission, import and spawning precede the measured runtime work.
        let metrics = scheduler.vm_registries().runtime_metrics.clone();
        let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
        let reductions_before = metrics.reductions_total();
        let before = dreamvm_term::storage_access_observation::snapshot();
        let mut yielded = 0;
        let mut observed = None;
        for _ in 0..DRIVE_BUDGET {
            match scheduler.run_one() {
                RunResult::Yielded(pid) if pid == entry => {
                    yielded += 1;
                    assert!(
                        !scheduler.test_has_resident_yielding_bif(&entry),
                        "{function}: relation retains no suspended comparison"
                    );
                    let now = dreamvm_term::storage_access_observation::snapshot();
                    assert_eq!(
                        if ordering {
                            now.order_pairs - before.order_pairs
                        } else {
                            now.exact_pairs - before.exact_pairs
                        },
                        (width + 1) as u64,
                        "{function}: all operand pairs complete before yielding"
                    );
                }

                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    observed = Some(decode_bool(value));
                    break;
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("{function} raised: {error:?}")
                }
                _ => {}
            }
        }
        assert_eq!(observed, Some(expected), "{function} at width {width}");
        assert_eq!(
            scheduler.vm_registries().gc_accounting.totals().0,
            collections_before,
            "{function}: measured equality window performs no collection"
        );
        let mut counts = dreamvm_term::storage_access_observation::snapshot();
        counts.exact_comparisons -= before.exact_comparisons;
        counts.exact_pairs -= before.exact_pairs;
        counts.order_comparisons -= before.order_comparisons;
        counts.order_pairs -= before.order_pairs;
        counts.semantic_child_root_admissions -= before.semantic_child_root_admissions;
        counts.semantic_seen_insertions -= before.semantic_seen_insertions;
        (
            metrics.reductions_total() - reductions_before,
            yielded,
            counts,
        )
    }
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    let owner = scheduler
        .activate_portable_module(Arc::new(lower_fixture(SITE_FIXTURE)))
        .unwrap();
    for (function, expected, ordering) in [
        ("bif_eq", true, false),
        ("gc_bif_eq", true, false),
        ("call_ext_eq", true, false),
        ("bif_ne", false, false),
        ("gc_bif_ne", false, false),
        ("call_ext_ne", false, false),
        ("equivalent_guard", true, false),
        ("equivalent_ne_guard", false, false),
        ("bif_exact_eq", true, false),
        ("gc_bif_exact_eq", true, false),
        ("call_ext_exact_eq", true, false),
        ("bif_exact_ne", false, false),
        ("gc_bif_exact_ne", false, false),
        ("call_ext_exact_ne", false, false),
        ("exact_guard", true, false),
        ("exact_ne_guard", false, false),
        ("bif_lt", false, true),
        ("gc_bif_lt", false, true),
        ("call_ext_lt", false, true),
        ("bif_gt", false, true),
        ("gc_bif_gt", false, true),
        ("call_ext_gt", false, true),
        ("bif_le", true, true),
        ("gc_bif_le", true, true),
        ("call_ext_le", true, true),
        ("bif_ge", true, true),
        ("gc_bif_ge", true, true),
        ("call_ext_ge", true, true),
        ("lt_guard", false, true),
        ("ge_guard", true, true),
    ] {
        let (tiny_reductions, tiny_yields, _) =
            measure(&mut scheduler, &owner, function, 1, expected, ordering);
        let (large_reductions, yielded, counts) =
            measure(&mut scheduler, &owner, function, 8_192, expected, ordering);
        assert_eq!(
            large_reductions, tiny_reductions,
            "{function}: completed traversal adds no reductions"
        );
        assert_eq!(
            yielded, tiny_yields,
            "{function}: traversal adds no scheduler yields"
        );
        assert!(
            if ordering {
                counts.order_comparisons
            } else {
                counts.exact_comparisons
            } > 0,
            "{function}: selected relation kernel runs"
        );
        assert!(
            if ordering {
                counts.order_pairs
            } else {
                counts.exact_pairs
            } > 4_096,
            "{function}: useful work crosses the former bound"
        );
        assert_eq!(
            counts.semantic_child_root_admissions, 0,
            "{function}: no child root admission"
        );
        assert_eq!(
            counts.semantic_seen_insertions, 0,
            "{function}: no legacy pair memoization"
        );
    }
    let owner = scheduler
        .activate_portable_module(Arc::new(lower_fixture(FIXTURE)))
        .unwrap();
    for function in ["min_first", "max_first", "cmp_equal"] {
        let (tiny, tiny_yields, _) = measure(&mut scheduler, &owner, function, 1, true, true);
        let (large, large_yields, counts) =
            measure(&mut scheduler, &owner, function, 8_192, true, true);
        assert_eq!(large, tiny, "{function}: no traversal reduction charge");
        assert_eq!(large_yields, tiny_yields, "{function}: no traversal yield");
        assert!(counts.order_comparisons > 0 && counts.order_pairs > 4_096);
        assert_eq!(counts.semantic_child_root_admissions, 0);
        assert_eq!(counts.semantic_seen_insertions, 0);
    }
    let owner = scheduler
        .activate_portable_module(Arc::new(lower_fixture(SITE_FIXTURE)))
        .unwrap();
    for (left, right, expected) in [
        (EtfTerm::Nil, EtfTerm::Nil, true),
        (EtfTerm::Integer(1), etf_float(1.0), false),
        (
            EtfTerm::Tuple(vec![EtfTerm::Integer(1)]),
            EtfTerm::Tuple(vec![etf_float(1.0)]),
            false,
        ),
        (
            EtfTerm::Atom(Atom::known("a")),
            EtfTerm::Tuple(vec![]),
            false,
        ),
    ] {
        assert_eq!(
            run_selected_bool(&mut scheduler, &owner, "exact_guard", vec![left, right]),
            expected,
            "the exact guard preserves both successor branches"
        );
    }
}

fn order_pairs() -> Vec<(EtfTerm, EtfTerm, i32, i32)> {
    let int = |value: i64| match i32::try_from(value) {
        Ok(value) => EtfTerm::Integer(value),
        Err(_) => EtfTerm::BigInt(erly_etf::BigInt {
            sign: if value < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits: value.unsigned_abs().to_le_bytes().to_vec(),
        }),
    };
    let tuple = |value| EtfTerm::Tuple(vec![value]);
    let map = |key, value| EtfTerm::Map(vec![(key, value)]);
    let many = |last_key, first_value| {
        EtfTerm::Map(
            (0..40)
                .rev()
                .map(|index| {
                    (
                        int(if index == 39 { last_key } else { index }),
                        int(if index == 0 { first_value } else { index }),
                    )
                })
                .collect(),
        )
    };
    let nested = |value| {
        EtfTerm::Map(
            (0..40)
                .rev()
                .map(|index| {
                    (
                        map(int(index), int(index)),
                        int(if index == 0 { value } else { index }),
                    )
                })
                .collect(),
        )
    };
    vec![
        (int(1), etf_float(1.0), -1, 0),
        (int(2), etf_float(1.0), -1, 1),
        (int(-2), etf_float(-1.0), -1, -1),
        (etf_float(-0.0), etf_float(0.0), -1, 0),
        (
            int(9_007_199_254_740_993),
            etf_float(9_007_199_254_740_992.0),
            -1,
            1,
        ),
        (
            int(-9_007_199_254_740_993),
            etf_float(-9_007_199_254_740_992.0),
            -1,
            -1,
        ),
        (tuple(int(2)), tuple(etf_float(1.0)), -1, 1),
        (map(int(1), int(99)), map(etf_float(1.0), int(-99)), -1, -1),
        (map(int(1), int(2)), map(int(1), etf_float(2.0)), -1, 0),
        (
            map(tuple(int(1)), int(99)),
            map(tuple(etf_float(1.0)), int(-99)),
            -1,
            -1,
        ),
        (
            map(map(int(1), int(2)), int(99)),
            map(map(int(1), etf_float(2.0)), int(-99)),
            -1,
            -1,
        ),
        (many(40, 99), many(41, -99), -1, -1),
        (many(40, -99), many(40, 99), -1, -1),
        (nested(1), nested(2), -1, -1),
        (
            EtfTerm::Binary(vec![0x80]),
            EtfTerm::Binary(vec![0x80, 0]),
            -1,
            -1,
        ),
        (
            EtfTerm::Tuple(vec![int(99)]),
            EtfTerm::Tuple(vec![int(-1), int(-1)]),
            -1,
            -1,
        ),
        (
            EtfTerm::List {
                elements: vec![int(1)],
                tail: Box::new(int(3)),
            },
            EtfTerm::List {
                elements: vec![etf_float(1.0)],
                tail: Box::new(int(2)),
            },
            -1,
            1,
        ),
    ]
}

#[test]
fn selected_order_sites_keep_key_mode_numeric_ties_and_both_guard_branches() {
    let (mut scheduler, owner) = scenario();
    let sites = scheduler
        .activate_portable_module(Arc::new(lower_fixture(SITE_FIXTURE)))
        .unwrap();
    for (left, right, total, arithmetic) in order_pairs() {
        for (left, right, total, arithmetic) in [
            (left.clone(), right.clone(), total, arithmetic),
            (right, left, -total, -arithmetic),
        ] {
            for (suffix, expected) in [
                ("lt", arithmetic < 0),
                ("gt", arithmetic > 0),
                ("le", arithmetic <= 0),
                ("ge", arithmetic >= 0),
            ] {
                for prefix in ["bif", "gc_bif", "call_ext"] {
                    let function = format!("{prefix}_{suffix}");
                    assert_eq!(
                        run_selected_bool(
                            &mut scheduler,
                            &sites,
                            &function,
                            vec![left.clone(), right.clone()]
                        ),
                        expected,
                        "{function}"
                    );
                }
                assert_eq!(
                    run_selected_bool(
                        &mut scheduler,
                        &owner,
                        suffix,
                        vec![left.clone(), right.clone()]
                    ),
                    expected,
                    "source {suffix}"
                );
            }
            for (function, expected) in
                [("lt_guard", arithmetic < 0), ("ge_guard", arithmetic >= 0)]
            {
                assert_eq!(
                    run_selected_bool(
                        &mut scheduler,
                        &sites,
                        function,
                        vec![left.clone(), right.clone()]
                    ),
                    expected,
                    "{function}"
                );
            }
            for (function, expected) in [
                ("cmp_less", total < 0),
                ("cmp_equal", total == 0),
                ("min_first", arithmetic <= 0),
                ("max_first", arithmetic >= 0),
            ] {
                assert_eq!(
                    run_selected_bool(
                        &mut scheduler,
                        &owner,
                        function,
                        vec![left.clone(), right.clone()]
                    ),
                    expected,
                    "{function}"
                );
            }
        }
    }
    for function in ["hybrid_key_order", "record_order"] {
        assert!(
            run_selected_bool(&mut scheduler, &owner, function, vec![]),
            "{function}"
        );
    }
    let operand = |last| {
        EtfTerm::Tuple(vec![
            EtfTerm::Integer(1),
            EtfTerm::List {
                elements: vec![EtfTerm::Integer(last)],
                tail: Box::new(EtfTerm::Nil),
            },
        ])
    };
    for (last, right, left) in [(1, true, false), (2, false, false), (3, false, true)] {
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &sites,
                "literal_right_lt_guard",
                vec![operand(last)]
            ),
            right
        );
        assert_eq!(
            run_selected_bool(
                &mut scheduler,
                &sites,
                "literal_left_lt_guard",
                vec![operand(last)]
            ),
            left
        );
    }
}

#[test]
fn borrowed_order_laws_match_pinned_otp_operators_and_qualified_cmp_term() {
    let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
        eprintln!("pinned OTP unavailable; order oracle excluded precisely");
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    // These map keys have no direct atom-key FlatMap shortcut. The documented
    // cmp_term atom-intern-history exception is not claimed by this oracle.
    let eval = format!(
        r#"
        {{module,compare}} = code:load_abs("{}"),
        M=fun(K,V)->#{{K=>V}} end,
        Many=fun(K,V)->maps:from_list([{{case I of 39->K; _->I end,case I of 0->V; _->I end}} || I<-lists:seq(0,39)]) end,
        Nested=fun(V)->maps:from_list([{{#{{I=>I}},case I of 0->V; _->I end}} || I<-lists:seq(0,39)]) end,
        P=[{{1,1.0}},{{2,1.0}},{{-2,-1.0}},{{-0.0,0.0}},
           {{9007199254740993,9007199254740992.0}},{{-9007199254740993,-9007199254740992.0}},
           {{{{2}},{{1.0}}}},{{M(1,99),M(1.0,-99)}},{{M(1,2),M(1,2.0)}},
           {{M({{1}},99),M({{1.0}},-99)}},{{M(M(1,2),99),M(M(1,2.0),-99)}},
           {{Many(40,99),Many(41,-99)}},{{Many(40,-99),Many(40,99)}},{{Nested(1),Nested(2)}},
           {{<<128>>,<<128,0>>}},{{{{99}},{{-1,-1}}}},{{[1|3],[1.0|2]}}],
        io:format("~w~n",[[{{erts_internal:cmp_term(A,B),if A<B->-1; A>B->1; true->0 end}} || {{A,B}}<-P]]),
        io:format("~w~n",[{{compare:hybrid_key_order(),compare:record_order(),
                            compare:min_first({{1}},{{1.0}}),compare:max_first({{1}},{{1.0}})}}]),
        halt()."#,
        fixture.display(),
    );
    let output = Command::new(otp.root().join("bin/erl"))
        .args(["+S", "2:2", "+A", "1", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned order oracle");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pairs = order_pairs()
        .into_iter()
        .map(|(_, _, total, arithmetic)| format!("{{{total},{arithmetic}}}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("[{pairs}]\n{{true,true,true,true}}\n")
    );
}
