#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `has_map_fields` execution.

use std::process::Command;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;

use dreamvm_bif_erlang::BifTable;

use dreamvm_ir::{DreamModule, lower};

use dreamvm_process::SpawnOpts;

use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

use erly_symbols::Atom;

const FIXTURE: &str = "map_ops_test";

const DRIVE_BUDGET: usize = 100_000;

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn flat_map() -> Term {
    Term::Map(vec![
        (Term::Integer(1), Term::Integer(10)),
        (Term::Integer(2), Term::Integer(20)),
    ])
}

fn hamt_map() -> Term {
    Term::Map(
        (0..40)
            .map(|value| (Term::Integer(value), Term::Integer(value * 10)))
            .collect(),
    )
}

fn literal_map() -> Term {
    Term::Map(vec![(atom("activated_key"), Term::Integer(1))])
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

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    BeginTuple(usize),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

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

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected has_map_fields result has one portable shape"));
    visitor.0
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse map_ops_test.beam");
        let module: DreamModule = lower(&repr, &bifs).expect("lower map fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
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
        let args = self
            .scheduler
            .prepare_selected_direct_entry(function, &args)
            .expect("qualify map fixture inputs in the selected VM");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            args,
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

#[test]
fn selected_has_map_fields_matches_pinned_otp() {
    std::thread::Builder::new()
        .name("has-map-fields-oracle".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(selected_has_map_fields_matches_pinned_otp_on_beam_stack)
        .expect("spawn production-sized map driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

fn selected_has_map_fields_matches_pinned_otp_on_beam_stack() {
    let atom_token = |name: &str| vec![Token::Atom(name.to_owned())];
    let mut scenario = Scenario::new();
    let flat = flat_map();
    let hamt = hamt_map();
    assert_eq!(
        scenario.run(
            "has_keys",
            vec![flat.clone(), Term::Integer(1), Term::Integer(2)]
        ),
        atom_token("present"),
    );
    assert_eq!(
        scenario.run("has_keys", vec![flat, Term::Integer(1), Term::Integer(3)]),
        atom_token("absent"),
    );
    assert_eq!(
        scenario.run(
            "has_keys",
            vec![hamt.clone(), Term::Integer(0), Term::Integer(39)]
        ),
        atom_token("present"),
    );
    assert_eq!(
        scenario.run(
            "has_keys",
            vec![hamt.clone(), Term::Integer(0), Term::Integer(99)]
        ),
        atom_token("absent"),
    );
    assert_eq!(
        scenario.run("has_literal", vec![literal_map()]),
        atom_token("present"),
    );
    assert_eq!(
        scenario.run(
            "preserve_on_miss",
            vec![hamt, Term::Integer(0), Term::Integer(99), atom("sentinel")],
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
