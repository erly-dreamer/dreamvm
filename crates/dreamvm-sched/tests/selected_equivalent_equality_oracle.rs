//! Real-BEAM differential for selected equality and arithmetic-order guards.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{GcRequest, Signal, SystemTaskKind};
use dreamvm_sched::{EntryPoint, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

const FIXTURE: &str = "compare";
const SITE_FIXTURE: &str = "comparison_bif_sites";
#[cfg(feature = "term-heap-kernel-migration")]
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
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact compare owner");
    (scheduler, owner)
}

fn cases() -> Vec<(&'static str, Vec<Term>, bool)> {
    let atom_a = || Term::atom(Atom::known("a"));
    let operator = |name: &'static [u8]| {
        Term::atom(Atom::from_utf8(name).expect("comparison operator is a valid atom"))
    };
    vec![
        ("eq", vec![Term::int(1), Term::float(1.0)], true),
        ("neq", vec![Term::int(1), Term::float(1.0)], false),
        ("exact_eq", vec![Term::int(1), Term::float(1.0)], false),
        ("exact_neq", vec![Term::int(1), Term::float(1.0)], true),
        ("gt", vec![Term::int(2), Term::int(1)], true),
        ("le", vec![Term::int(1), Term::int(1)], true),
        (
            "eq",
            vec![
                Term::tuple2(Term::int(1), Term::cons(Term::int(1), Term::nil())),
                Term::tuple2(Term::float(1.0), Term::cons(Term::float(1.0), Term::nil())),
            ],
            true,
        ),
        (
            "eq",
            vec![
                Term::map_from_pairs(vec![(Term::int(1), Term::int(1))]),
                Term::map_from_pairs(vec![(Term::float(1.0), Term::float(1.0))]),
            ],
            false,
        ),
        (
            "eq",
            vec![
                Term::map_from_pairs(vec![(atom_a(), Term::int(1))]),
                Term::map_from_pairs(vec![(atom_a(), Term::float(1.0))]),
            ],
            true,
        ),
        ("ge", vec![Term::int(1), Term::float(1.0)], true),
        ("lt", vec![Term::int(1), Term::float(1.5)], true),
        (
            "ge",
            vec![
                Term::int(9_007_199_254_740_993),
                Term::float(9_007_199_254_740_992.0),
            ],
            true,
        ),
        ("lt", vec![Term::int(-2), Term::float(-1.5)], true),
        (
            "lt",
            vec![
                Term::tuple2(Term::int(1), Term::cons(Term::int(1), Term::nil())),
                Term::tuple2(Term::float(1.0), Term::cons(Term::int(2), Term::nil())),
            ],
            true,
        ),
        (
            "lt",
            vec![
                Term::map_from_pairs(vec![(Term::int(1), Term::int(1))]),
                Term::map_from_pairs(vec![(Term::float(1.0), Term::int(1))]),
            ],
            true,
        ),
        (
            "ge",
            vec![
                Term::map_from_pairs(vec![(atom_a(), Term::int(1))]),
                Term::map_from_pairs(vec![(atom_a(), Term::float(1.0))]),
            ],
            true,
        ),
        (
            "apply_compare",
            vec![operator(b"=="), Term::int(1), Term::float(1.0)],
            true,
        ),
        ("nested_hybrid_eq", vec![], true),
        ("nested_hybrid_exact_eq", vec![], false),
        ("nested_hybrid_order", vec![], true),
        ("max_numeric_first", vec![], true),
        ("min_numeric_first", vec![], true),
        ("max_nested_hybrid_first", vec![], true),
        ("min_nested_hybrid_first", vec![], true),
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_compare_fixture_matches_beam_equivalent_equality() {
    let (mut scheduler, owner) = scenario();
    for (function, args, expected) in cases() {
        let function_atom = scheduler
            .atom_table()
            .intern(function)
            .expect("intern compare function");
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&owner),
            EntryPoint {
                function: function_atom,
                args,
            },
            SpawnOpts::default(),
        );
        let result = scheduler
            .run_entry(&pid)
            .unwrap_or_else(|error| panic!("compare:{function}/2 must run: {error:?}"));
        let expected_atom = if expected { "true" } else { "false" };
        assert!(
            matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected_atom),
            "compare:{function}/2 must return {expected_atom}, got {result:?}",
        );
    }

    let module = lower_fixture(SITE_FIXTURE);
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate comparison dispatch-site owner");
    for function in ["bif_eq", "gc_bif_eq", "call_ext_eq"] {
        let function_atom = scheduler
            .atom_table()
            .intern(function)
            .expect("intern comparison site function");
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&owner),
            EntryPoint {
                function: function_atom,
                args: vec![Term::int(1), Term::float(1.0)],
            },
            SpawnOpts::default(),
        );
        let result = scheduler
            .run_entry(&pid)
            .unwrap_or_else(|error| panic!("comparison_bif_sites:{function}/2: {error:?}"));
        assert!(matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"));
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct BoolVisitor(Option<bool>);

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_bool(value: OwnedTerm) -> bool {
    let mut visitor = BoolVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected compare result has one boolean atom");
    visitor.0.expect("selected compare result visits one atom")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_selected_bool(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: Vec<Term>,
) -> bool {
    let function_atom = scheduler
        .atom_table()
        .intern(function)
        .expect("intern compare function");
    let entry = scheduler.spawn_activated_module(
        Arc::clone(owner),
        EntryPoint {
            function: function_atom,
            args,
        },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return decode_bool(value);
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            vec![Term::int(1), Term::float(1.0)],
        ));
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn stop_gc_requester(scheduler: &mut Scheduler, requester: &dreamvm_term::Pid) {
    assert!(
        scheduler.test_with_resident_ops(|residents| {
            residents.send(requester, Term::atom(Atom::known("stop")))
        }),
        "comparison GC requester remains alive",
    );
    scheduler.wake_for_signal(requester.clone());
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, _) if &pid == requester => return,
            RunResult::Exited(pid, reason, _) if &pid == requester => {
                panic!("comparison GC requester exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if &pid == requester => {
                panic!("comparison GC requester raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while draining comparison GC requester")
            }
            _ => {}
        }
    }
    panic!("comparison GC requester exceeded its cleanup budget")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_nested_hybrid_comparison_survives_collection_while_pair_is_live() {
    let (mut scheduler, owner) = scenario();
    let requester_function = scheduler
        .atom_table()
        .intern("gc_requester")
        .expect("intern comparison GC requester");
    let requester = scheduler.spawn_activated_module(
        Arc::clone(&owner),
        EntryPoint {
            function: requester_function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert!(matches!(
        scheduler.run_one(),
        RunResult::Waiting(pid) if pid == requester
    ));

    let function = scheduler
        .atom_table()
        .intern("nested_hybrid_eq")
        .expect("intern nested Hybrid comparison");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let mut requested = false;
    let mut observed = None;
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == entry => {
                let pair_is_live = scheduler
                    .test_with_resident(&entry, |process| process.has_resident_yielding_bif())
                    .unwrap_or(false);
                if pair_is_live && !requested {
                    let reply_to = requester.clone();
                    scheduler
                        .test_with_resident_mut_preserving_membership(&entry, |process| {
                            process.push_signal(Signal::SystemTask {
                                request_id: Term::int(91_001),
                                requester: reply_to,
                                kind: SystemTaskKind::GarbageCollect {
                                    mode: GcRequest::Major,
                                },
                            });
                        })
                        .expect("yielded comparison process remains resident");
                    requested = true;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                observed = Some(decode_bool(value));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected Hybrid comparison exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected Hybrid comparison raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected Hybrid comparison")
            }
            _ => {}
        }
    }
    assert_eq!(observed, Some(true));
    assert!(
        requested,
        "collection is requested only while the pair holder is live"
    );
    assert_eq!(
        scheduler.test_with_resident(&requester, |process| process.inbox.message_len()),
        Some(1),
        "the forced major collection publishes its completion before comparison exit",
    );
    assert!(scheduler.vm_registries().gc_accounting.totals().0 > collections_before);
    stop_gc_requester(&mut scheduler, &requester);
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
          compare:max_nested_hybrid_first(), compare:min_nested_hybrid_first()]]), \
         io:format(\"~0p~n\", [{{comparison_bif_sites:bif_eq(1,1.0), \
          comparison_bif_sites:gc_bif_eq(1,1.0), \
          comparison_bif_sites:call_ext_eq(1,1.0)}}]), halt().",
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
        "[true,false,false,true,true,true,true,false,true,true,true,true,true,true,true,true,true,true,false,true,true,true,true,true]\n{true,true,true}\n"
    );
}
