//! Real-BEAM differential for selected `has_map_fields` execution.

use std::process::Command;

#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ir::{DreamModule, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test_harness::Harness;
use erly_symbols::Atom;

const FIXTURE: &str = "map_ops_test";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

fn flat_map() -> Term {
    Term::map_from_pairs(vec![
        (Term::int(1), Term::int(10)),
        (Term::int(2), Term::int(20)),
    ])
}

fn hamt_map() -> Term {
    Term::map_from_pairs(
        (0..40)
            .map(|value| (Term::int(value), Term::int(value * 10)))
            .collect(),
    )
}

fn literal_map() -> Term {
    Term::map_from_pairs(vec![(atom("activated_key"), Term::int(1))])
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
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Flat = #{{1 => 10, 2 => 20}}, \
         Hamt = maps:from_list([{{I,I*10}} || I <- lists:seq(0,39)]), \
         Literal = #{{activated_key => 1}}, \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [map_ops_test:has_keys(Flat,1,2), \
          map_ops_test:has_keys(Flat,1,3), \
          map_ops_test:has_keys(Hamt,0,39), \
          map_ops_test:has_keys(Hamt,0,99), \
          map_ops_test:has_literal(Literal), \
          map_ops_test:preserve_on_miss(Hamt,0,99,sentinel)]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP has_map_fields oracle");
    assert!(
        output.status.success(),
        "OTP has_map_fields oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_default(harness: &mut Harness, function: &str, args: &[Term]) -> Term {
    harness
        .run_scheduled(FIXTURE, function, args)
        .result
        .unwrap_or_else(|error| panic!("{function} raised: {error:?}"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_has_map_fields_matches_pinned_otp() {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let flat = flat_map();
    let hamt = hamt_map();
    assert_eq!(
        run_default(
            &mut harness,
            "has_keys",
            &[flat.clone(), Term::int(1), Term::int(2)],
        ),
        atom("present"),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "has_keys",
            &[flat, Term::int(1), Term::int(3)],
        ),
        atom("absent"),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "has_keys",
            &[hamt.clone(), Term::int(0), Term::int(39)],
        ),
        atom("present"),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "has_keys",
            &[hamt.clone(), Term::int(0), Term::int(99)],
        ),
        atom("absent"),
    );
    assert_eq!(
        run_default(&mut harness, "has_literal", &[literal_map()]),
        atom("present"),
    );
    assert_eq!(
        run_default(
            &mut harness,
            "preserve_on_miss",
            &[hamt, Term::int(0), Term::int(99), atom("sentinel")],
        ),
        Term::tuple(vec![atom("absent"), atom("sentinel")]),
    );

    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; has_map_fields oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "present\nabsent\npresent\nabsent\npresent\n{absent,sentinel}\n",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    BeginTuple(usize),
    End,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct TokenVisitor(Vec<Token>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected has_map_fields result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected has_map_fields result has one portable shape");
    visitor.0
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse map_ops_test.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower map fixture");
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected map owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str, args: Vec<Term>) -> Vec<Token> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern map fixture function");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint { function, args },
            SpawnOpts::default(),
        );
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected has_map_fields fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected has_map_fields fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected has_map_fields fixture")
                }
                _ => {}
            }
        }
        panic!("selected has_map_fields fixture exceeded its scheduler budget")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_has_map_fields_matches_pinned_otp() {
    let atom_token = |name: &str| vec![Token::Atom(name.to_owned())];
    let mut scenario = Scenario::new();
    let flat = flat_map();
    let hamt = hamt_map();
    assert_eq!(
        scenario.run("has_keys", vec![flat.clone(), Term::int(1), Term::int(2)]),
        atom_token("present"),
    );
    assert_eq!(
        scenario.run("has_keys", vec![flat, Term::int(1), Term::int(3)]),
        atom_token("absent"),
    );
    assert_eq!(
        scenario.run("has_keys", vec![hamt.clone(), Term::int(0), Term::int(39)]),
        atom_token("present"),
    );
    assert_eq!(
        scenario.run("has_keys", vec![hamt.clone(), Term::int(0), Term::int(99)]),
        atom_token("absent"),
    );
    assert_eq!(
        scenario.run("has_literal", vec![literal_map()]),
        atom_token("present"),
    );
    assert_eq!(
        scenario.run(
            "preserve_on_miss",
            vec![hamt, Term::int(0), Term::int(99), atom("sentinel")],
        ),
        vec![
            Token::BeginTuple(2),
            Token::Atom("absent".to_owned()),
            Token::Atom("sentinel".to_owned()),
            Token::End,
        ],
    );
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; has_map_fields oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "present\nabsent\npresent\nabsent\npresent\n{absent,sentinel}\n",
    );
}
