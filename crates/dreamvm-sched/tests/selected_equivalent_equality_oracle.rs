//! Real-BEAM differential for selected equality and arithmetic-order guards.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

const FIXTURE: &str = "compare";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse compare.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower compare fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact compare owner");
    (scheduler, owner)
}

fn cases() -> Vec<(&'static str, Vec<Term>, bool)> {
    let atom_a = || Term::atom(Atom::known("a"));
    vec![
        ("eq", vec![Term::int(1), Term::float(1.0)], true),
        ("neq", vec![Term::int(1), Term::float(1.0)], false),
        ("exact_eq", vec![Term::int(1), Term::float(1.0)], false),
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
    ]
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
#[test]
fn selected_compare_fixture_matches_beam_equivalent_equality() {
    let (mut scheduler, owner) = scenario();
    for (function, args, expected) in cases() {
        let function_atom = scheduler
            .atom_table()
            .intern(function)
            .expect("intern compare function");
        let entry = scheduler.spawn_activated_module(
            Arc::clone(&owner),
            EntryPoint {
                function: function_atom,
                args,
            },
            SpawnOpts::default(),
        );
        let mut observed = None;
        for _ in 0..DRIVE_BUDGET {
            match scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    observed = Some(decode_bool(value));
                    break;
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
        assert_eq!(
            observed,
            Some(expected),
            "selected compare:{function}/2 result",
        );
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
    let eval = format!(
        "{{module,compare}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [compare:eq(1,1.0), compare:neq(1,1.0), compare:exact_eq(1,1.0), \
          compare:eq({{1,[1]}},{{1.0,[1.0]}}), \
          compare:eq(#{{1=>1}},#{{1.0=>1.0}}), \
          compare:eq(#{{a=>1}},#{{a=>1.0}}), \
          compare:ge(1,1.0), compare:lt(1,1.5), \
          compare:ge(9007199254740993,9007199254740992.0), \
          compare:lt(-2,-1.5), \
          compare:lt({{1,[1]}},{{1.0,[2]}}), \
          compare:lt(#{{1=>1}},#{{1.0=>1}}), \
          compare:ge(#{{a=>1}},#{{a=>1.0}})]), halt().",
        fixture_stem.display(),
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
        "true\nfalse\nfalse\ntrue\nfalse\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n"
    );
}
