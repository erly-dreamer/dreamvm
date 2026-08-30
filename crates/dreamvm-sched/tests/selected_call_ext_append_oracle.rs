//! Real-BEAM differential for selected `erlang:++/2` `call_ext` settlement.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use dreamvm_term::{Pid as DreamPid, Term};
use erly_symbols::Atom;

const FIXTURE: &str = "call_ext_append_probe";
const DRIVE_BUDGET: usize = 100_000;
const EXPECTED_OTP: &str =
    "{[1,2,3,4],tail,[1,2|tail],{error,badarg,{erlang,'++',[[1|tail],[2]]}}}\n";

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("fixture atoms are valid"))
}

fn list(values: impl IntoIterator<Item = Term>) -> Term {
    improper_list(values, Term::nil())
}

fn improper_list(values: impl IntoIterator<Item = Term>, tail: Term) -> Term {
    let mut values = values.into_iter().collect::<Vec<_>>();
    let mut result = tail;
    while let Some(value) = values.pop() {
        result = Term::cons(value, result);
    }
    result
}

fn expected_term() -> Term {
    let tail = atom("tail");
    let improper_left = improper_list([Term::int(1)], tail.clone());
    let frame_args = list([improper_left, list([Term::int(2)])]);
    let frame = Term::tuple(vec![atom("erlang"), atom("++"), frame_args]);
    let error = Term::tuple(vec![atom("error"), atom("badarg"), frame]);
    Term::tuple(vec![
        list([Term::int(1), Term::int(2), Term::int(3), Term::int(4)]),
        tail.clone(),
        improper_list([Term::int(1), Term::int(2)], tail),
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
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact append fixture owner");
    (scheduler, owner)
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
        "{{module,call_ext_append_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [call_ext_append_probe:run()]), halt().",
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_call_ext_append_matches_pinned_otp() {
    let (mut scheduler, owner) = configured_scheduler();
    let entry = spawn_run(&mut scheduler, owner);
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(value, expected_term());
                let Some(otp) = run_pinned_otp() else {
                    eprintln!("pinned OTP unavailable; append oracle excluded precisely");
                    return;
                };
                assert_eq!(otp, EXPECTED_OTP);
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("append fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("append fixture raised outside its catcher: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving append fixture")
            }
            _ => {}
        }
    }
    panic!("append fixture exceeded its scheduler budget")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
    Nil,
    BeginTuple(usize),
    BeginCons,
    End,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct TokenVisitor(Vec<Token>);

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn expected_tokens(term: Term) -> Vec<Token> {
    fn push(term: Term, output: &mut Vec<Token>) {
        match term.into_repr_owned() {
            dreamvm_term::ReprOwned::Atom(value) => {
                output.push(Token::Atom(value.atom().as_str().to_owned()));
            }
            dreamvm_term::ReprOwned::Int(value) => output.push(Token::Small(value)),
            dreamvm_term::ReprOwned::Nil => output.push(Token::Nil),
            dreamvm_term::ReprOwned::Tuple(fields) => {
                output.push(Token::BeginTuple(fields.len()));
                for field in fields {
                    push(field, output);
                }
                output.push(Token::End);
            }
            dreamvm_term::ReprOwned::Cons(head, tail) => {
                output.push(Token::BeginCons);
                push(head, output);
                push(tail, output);
                output.push(Token::End);
            }
            _ => panic!("append result uses only scalar, list, and tuple values"),
        }
    }
    let mut output = Vec::new();
    push(term, &mut output);
    output
}

#[cfg(feature = "term-heap-kernel-migration")]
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
                    .expect("selected append result has the exact OTP shape");
                assert_eq!(visitor.0, expected_tokens(expected_term()));
                let Some(otp) = run_pinned_otp() else {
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
