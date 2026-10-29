#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `init:get_argument/1` settlement.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::InitArgs;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};
use erly_symbols::Atom;

const FIXTURE: &str = "init_get_argument_probe";
const DRIVE_BUDGET: usize = 100_000;

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn list(values: impl IntoIterator<Item = Term>) -> Term {
    Term::List {
        elements: values.into_iter().collect(),
        tail: Box::new(Term::Nil),
    }
}

fn charlist(value: &str) -> Term {
    list(
        value
            .chars()
            .map(|character| Term::Integer(i32::try_from(u32::from(character)).unwrap())),
    )
}

fn expected_term() -> Term {
    let occurrences = list([
        list([charlist("alpha"), charlist("beta")]),
        list([charlist("gamma")]),
    ]);
    let answer = Term::Tuple(vec![atom("ok"), occurrences]);
    Term::Tuple(vec![answer, atom("error")])
}

fn configured_scheduler() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse init_get_argument_probe.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower init argument fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    scheduler.set_init_args(
        InitArgs::from_pairs([
            ("-dream_probe", vec!["alpha".to_owned(), "beta".to_owned()]),
            ("-dream_probe", vec!["gamma".to_owned()]),
        ])
        .with_plain_arguments(vec!["plain_alpha".to_owned(), "plain_beta".to_owned()]),
    );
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
            _ => return Err("unexpected selected init argument result family"),
        });
        Ok(())
    }
}

fn expected_tokens(term: Term) -> Vec<Token> {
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
            Term::List { elements, tail } => {
                for element in elements {
                    output.push(Token::BeginCons);
                    push(element, output);
                }
                push(tail, output);
                output.extend((0..elements.len()).map(|_| Token::End));
            }
            _ => panic!("expected init argument term uses only scalar/list/tuple values"),
        }
    }

    let mut output = Vec::new();
    push(&term, &mut output);
    output
}

#[test]
fn selected_init_get_argument_matches_pinned_otp() {
    std::thread::Builder::new()
        .name("init-get-argument-oracle".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(selected_init_get_argument_matches_pinned_otp_on_beam_stack)
        .expect("spawn production-sized init argument driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

fn selected_init_get_argument_matches_pinned_otp_on_beam_stack() {
    let (mut scheduler, owner) = configured_scheduler();
    let function = scheduler
        .atom_table()
        .intern("read_pair")
        .expect("intern fixture function");
    let arguments = scheduler
        .prepare_selected_direct_entry(function, &[atom("dream_probe"), atom("missing_probe")])
        .expect("qualify init argument entry in its VM");
    let entry = scheduler.spawn_activated_module(owner, arguments, SpawnOpts::default());
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                let mut visitor = TokenVisitor::default();
                value.visit_consuming(&mut visitor).unwrap_or_else(|_| {
                    panic!("selected init argument result has the exact OTP shape")
                });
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

#[test]
fn bare_init_argument_queries_keep_canonical_metadata_without_a_relay() {
    std::thread::Builder::new()
        .name("bare-init-queries".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let (mut scheduler, owner) = configured_scheduler();
            let function = scheduler.atom_table().intern("read_bare").unwrap();
            let arguments = scheduler
                .prepare_selected_direct_entry(function, &[])
                .unwrap();
            let entry = scheduler.spawn_activated_module(owner, arguments, SpawnOpts::default());
            let Term::Tuple(ref pair) = expected_term() else {
                unreachable!()
            };
            let expected = Term::Tuple(vec![
                pair[0].clone(),
                list([charlist("alpha"), charlist("beta")]),
                list([charlist("plain_alpha"), charlist("plain_beta")]),
            ]);
            for _ in 0..DRIVE_BUDGET {
                match scheduler.run_one() {
                    RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                        let mut visitor = TokenVisitor::default();
                        value.visit_consuming(&mut visitor).unwrap_or_else(|_| {
                            panic!("bare queries retain their complete result")
                        });
                        assert_eq!(visitor.0, expected_tokens(expected));
                        return;
                    }
                    RunResult::Exited(pid, reason, _) if pid == entry => {
                        panic!("bare init queries exited: {reason:?}")
                    }
                    RunResult::Exception(pid, error) if pid == entry => {
                        panic!("bare init queries raised: {error:?}")
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("bare init query VM terminated")
                    }
                    _ => {}
                }
            }
            panic!("bare init queries exceeded the original scheduler budget");
        })
        .expect("spawn original-sized bare init driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}
