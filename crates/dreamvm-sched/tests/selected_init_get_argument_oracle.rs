//! Real-BEAM differential for selected `init:get_argument/1` settlement.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::InitArgs;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_symbols::Atom;

const FIXTURE: &str = "init_get_argument_probe";
const DRIVE_BUDGET: usize = 100_000;

fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

fn list(values: impl IntoIterator<Item = Term>) -> Term {
    let mut values = values.into_iter().collect::<Vec<_>>();
    let mut result = Term::nil();
    while let Some(value) = values.pop() {
        result = Term::cons(value, result);
    }
    result
}

fn charlist(value: &str) -> Term {
    list(
        value
            .chars()
            .map(|character| Term::int(i64::from(u32::from(character)))),
    )
}

fn expected_term() -> Term {
    let occurrences = list([
        list([charlist("alpha"), charlist("beta")]),
        list([charlist("gamma")]),
    ]);
    let answer = Term::tuple(vec![atom("ok"), occurrences]);
    Term::tuple(vec![answer, atom("error")])
}

fn configured_scheduler() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse init_get_argument_probe.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower init argument fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    scheduler.set_init_args(InitArgs::from_pairs([
        ("-dream_probe", vec!["alpha".to_owned(), "beta".to_owned()]),
        ("-dream_probe", vec!["gamma".to_owned()]),
    ]));
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact init argument fixture owner");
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
        "{{module,init_get_argument_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", \
         [init_get_argument_probe:read_pair(dream_probe,missing_probe)]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args([
            "-noshell",
            "-dream_probe",
            "alpha",
            "beta",
            "-dream_probe",
            "gamma",
            "-eval",
        ])
        .arg(eval)
        .output()
        .expect("run pinned OTP init argument oracle");
    assert!(
        output.status.success(),
        "OTP init argument oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_init_get_argument_matches_pinned_otp() {
    let (mut scheduler, owner) = configured_scheduler();
    let function = scheduler
        .atom_table()
        .intern("read_pair")
        .expect("intern fixture function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: vec![atom("dream_probe"), atom("missing_probe")],
        },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(value, expected_term());
                let Some(otp) = run_pinned_otp() else {
                    eprintln!("pinned OTP unavailable; init argument oracle excluded precisely");
                    return;
                };
                assert_eq!(otp, "{{ok,[[\"alpha\",\"beta\"],[\"gamma\"]]},error}\n");
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("init argument fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("init argument fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving init argument fixture")
            }
            _ => {}
        }
    }
    panic!("init argument fixture exceeded its scheduler budget")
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
            _ => return Err("unexpected selected init argument result family"),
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
            _ => panic!("expected init argument term uses only scalar/list/tuple values"),
        }
    }
    let mut output = Vec::new();
    push(term, &mut output);
    output
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_init_get_argument_matches_pinned_otp() {
    let (mut scheduler, owner) = configured_scheduler();
    let function = scheduler
        .atom_table()
        .intern("read_pair")
        .expect("intern fixture function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: vec![atom("dream_probe"), atom("missing_probe")],
        },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                let mut visitor = TokenVisitor::default();
                value
                    .visit_consuming(&mut visitor)
                    .expect("selected init argument result has the exact OTP shape");
                assert_eq!(visitor.0, expected_tokens(expected_term()));
                let Some(otp) = run_pinned_otp() else {
                    eprintln!("pinned OTP unavailable; init argument oracle excluded precisely");
                    return;
                };
                assert_eq!(otp, "{{ok,[[\"alpha\",\"beta\"],[\"gamma\"]]},error}\n");
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected init argument fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected init argument fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected init argument fixture")
            }
            _ => {}
        }
    }
    panic!("selected init argument fixture exceeded its scheduler budget")
}
