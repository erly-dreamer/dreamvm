#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `erlang:++/2` `call_ext` settlement.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};

use dreamvm_term::Pid as DreamPid;
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term;
use erly_symbols::Atom;

const FIXTURE: &str = "call_ext_append_probe";
const DRIVE_BUDGET: usize = 100_000;
const EXPECTED_OTP: &str =
    "{[1,2,3,4],tail,[1,2|tail],{error,badarg,{erlang,'++',[[1|tail],[2]]}}}\n";
const EXPECTED_IDENTITY_CASES_OTP: &str =
    "{not_a_list,1,2,31,32,8193,{error,badarg,{erlang,'++',[[1|tail],[]]}}}\n";
const EXPECTED_NAMED_CASE_OTP: &str =
    "{[1,2,3,4],tail,[1,2|tail],{error,badarg,{erlang,append,[[1|tail],[2]]}},8193,{8194,last}}";

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atoms are valid"))
}

fn list(values: impl IntoIterator<Item = Term>) -> Term {
    improper_list(values, Term::Nil)
}

fn improper_list(values: impl IntoIterator<Item = Term>, tail: Term) -> Term {
    Term::List {
        elements: values.into_iter().collect(),
        tail: Box::new(tail),
    }
}

fn expected_term() -> Term {
    Term::Tuple(append_results("++"))
}

fn append_results(function: &str) -> Vec<Term> {
    let tail = atom("tail");
    let improper_left = improper_list([Term::SmallInteger(1)], tail.clone());
    let frame_args = list([improper_left, list([Term::SmallInteger(2)])]);
    let frame = Term::Tuple(vec![atom("erlang"), atom(function), frame_args]);
    let error = Term::Tuple(vec![atom("error"), atom("badarg"), frame]);
    vec![
        list([
            Term::SmallInteger(1),
            Term::SmallInteger(2),
            Term::SmallInteger(3),
            Term::SmallInteger(4),
        ]),
        tail.clone(),
        improper_list([Term::SmallInteger(1), Term::SmallInteger(2)], tail),
        error,
    ]
}

fn expected_named_cases_term() -> Term {
    let mut results = append_results("append");
    results.push(Term::Integer(8_193));
    results.push(Term::Tuple(vec![Term::Integer(8_194), atom("last")]));
    let case = Term::Tuple(results);
    Term::Tuple(vec![case.clone(), case.clone(), case])
}

fn expected_identity_cases_term() -> Term {
    let args = list([
        improper_list([Term::SmallInteger(1)], atom("tail")),
        Term::Nil,
    ]);
    let frame = Term::Tuple(vec![atom("erlang"), atom("++"), args]);
    let error = Term::Tuple(vec![atom("error"), atom("badarg"), frame]);
    Term::Tuple(vec![
        atom("not_a_list"),
        Term::SmallInteger(1),
        Term::SmallInteger(2),
        Term::SmallInteger(31),
        Term::SmallInteger(32),
        Term::Integer(8_193),
        error,
    ])
}

fn configured_scheduler() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse call_ext_append_probe.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower append fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact append fixture owner");
    (scheduler, owner)
}

fn run_pinned_otp(entry: &str) -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,call_ext_append_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [call_ext_append_probe:{entry}()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP append oracle");
    assert!(
        output.status.success(),
        "OTP append oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

fn spawn_run(
    scheduler: &mut Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
) -> DreamPid {
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern fixture function");
    scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    )
}

fn spawn_function(
    scheduler: &mut Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    name: &str,
) -> DreamPid {
    let function = scheduler
        .atom_table()
        .intern(name)
        .expect("intern fixture function");
    scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
    Nil,
    BeginTuple(usize),
    BeginCons,
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::Nil => Token::Nil,
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => Token::BeginCons,
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected append result family"),
        });
        Ok(())
    }
}

fn expected_tokens(term: Term) -> Vec<Token> {
    fn push_list(values: &[Term], tail: &Term, output: &mut Vec<Token>) {
        if let Some((head, rest)) = values.split_first() {
            output.push(Token::BeginCons);
            push(head, output);
            push_list(rest, tail, output);
            output.push(Token::End);
        } else {
            push(tail, output);
        }
    }
    fn push(term: &Term, output: &mut Vec<Token>) {
        match term {
            Term::Atom(value) => output.push(Token::Atom(value.as_str().to_owned())),
            Term::SmallInteger(value) => output.push(Token::Small(i64::from(*value))),
            Term::Integer(value) => output.push(Token::Small(i64::from(*value))),
            Term::Nil => output.push(Token::Nil),
            Term::Tuple(fields) => {
                output.push(Token::BeginTuple(fields.len()));
                for field in fields {
                    push(field, output);
                }
                output.push(Token::End);
            }
            Term::List { elements, tail } => push_list(elements, tail, output),
            _ => panic!("append result uses only scalar, list, and tuple values"),
        }
    }
    let mut output = Vec::new();
    push(&term, &mut output);
    output
}

#[test]
fn selected_call_ext_append_matches_pinned_otp() {
    let (mut scheduler, owner) = configured_scheduler();
    let entry = spawn_run(&mut scheduler, owner);
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                let mut visitor = TokenVisitor::default();
                value
                    .visit_consuming(&mut visitor)
                    .unwrap_or_else(|_| panic!("selected append result has the exact OTP shape"));
                assert_eq!(visitor.0, expected_tokens(expected_term()));
                let Some(otp) = run_pinned_otp("run") else {
                    eprintln!("pinned OTP unavailable; append oracle excluded precisely");
                    return;
                };
                assert_eq!(otp, EXPECTED_OTP);
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected append fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected append fixture raised outside its catcher: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected append fixture")
            }
            _ => {}
        }
    }
    panic!("selected append fixture exceeded its scheduler budget")
}

#[test]
fn selected_nil_rhs_append_cases_match_pinned_otp() {
    let (mut scheduler, owner) = configured_scheduler();
    let entry = spawn_function(&mut scheduler, owner, "run_identity_cases");
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                let mut visitor = TokenVisitor::default();
                value
                    .visit_consuming(&mut visitor)
                    .unwrap_or_else(|_| panic!("selected append boundary result has exact shape"));
                assert_eq!(visitor.0, expected_tokens(expected_identity_cases_term()));
                let Some(otp) = run_pinned_otp("run_identity_cases") else {
                    eprintln!("pinned OTP unavailable; append identity oracle excluded precisely");
                    return;
                };
                assert_eq!(otp, EXPECTED_IDENTITY_CASES_OTP);
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected append identity fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected append identity fixture raised outside its catcher: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected append identity fixture")
            }
            _ => {}
        }
    }
    panic!("selected append identity fixture exceeded its scheduler budget")
}

#[test]
fn selected_named_append_routes_match_pinned_otp() {
    let Some(otp) = run_pinned_otp("run_named_cases") else {
        eprintln!("pinned OTP unavailable; named append oracle excluded precisely");
        return;
    };
    assert_eq!(otp, format!("{{{0},{0},{0}}}\n", EXPECTED_NAMED_CASE_OTP));

    let (mut scheduler, owner) = configured_scheduler();
    let entry = spawn_function(&mut scheduler, owner, "run_named_cases");
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                let mut visitor = TokenVisitor::default();
                value
                    .visit_consuming(&mut visitor)
                    .unwrap_or_else(|_| panic!("named append result has exact shape"));
                assert_eq!(visitor.0, expected_tokens(expected_named_cases_term()));
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("named append fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("named append fixture raised outside its catcher: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving named append fixture")
            }
            _ => {}
        }
    }
    panic!("named append fixture exceeded its scheduler budget")
}
