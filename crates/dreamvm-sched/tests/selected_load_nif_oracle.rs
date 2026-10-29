#![cfg(feature = "beam")]

//! Real-BEAM oracle for selected direct and dynamic `load_nif/2` routing.
//!
//! OTP implements a direct call as an instruction with caller-code identity,
//! while its ordinary BIF stub rejects dynamic apply before inspecting the
//! arguments (`erts/emulator/beam/erl_nif.c::load_nif_2`). DREAM has no C NIF
//! loader, but the selected runtime still preserves OTP's direct badarg,
//! dynamic bad_lib, and missing-library load_failed result families.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "apply_intercept_dispatch_test";
const DRIVE_BUDGET: usize = 100_000;
const BAD_LIB_TEXT: &str = "load_nif/2 must be explicitly called from the NIF module. \
                            It cannot be called through apply/3.";

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn charlist(value: &str) -> EtfTerm {
    EtfTerm::List {
        elements: value
            .chars()
            .map(|character| EtfTerm::Integer(i32::try_from(u32::from(character)).unwrap()))
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn dynamic_bad_lib() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("error"),
        EtfTerm::Tuple(vec![atom("bad_lib"), charlist(BAD_LIB_TEXT)]),
    ])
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
        "{{module,apply_intercept_dispatch_test}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n\", [ \
           apply_intercept_dispatch_test:direct_load_nif_badarg(), \
           apply_intercept_dispatch_test:dynamic_load_nif_bad_lib(), \
           apply_intercept_dispatch_test:direct_load_nif_missing_class() \
         ]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP load_nif oracle");
    assert!(
        output.status.success(),
        "OTP load_nif oracle failed: {}",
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
            _ => return Err("unexpected selected load_nif result family"),
        });
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected load_nif result has the expected portable shape"));
    visitor.0
}

fn expected_tokens(term: EtfTerm) -> Vec<Token> {
    fn push(term: &EtfTerm, output: &mut Vec<Token>) {
        match term {
            EtfTerm::Atom(value) => output.push(Token::Atom(value.as_str().to_owned())),
            EtfTerm::Integer(value) => output.push(Token::Small(i64::from(*value))),
            EtfTerm::Nil => output.push(Token::Nil),
            EtfTerm::Tuple(fields) => {
                output.push(Token::BeginTuple(fields.len()));
                for field in fields {
                    push(field, output);
                }
                output.push(Token::End);
            }
            EtfTerm::List { elements, tail } => {
                let count = elements.len();
                for element in elements {
                    output.push(Token::BeginCons);
                    push(element, output);
                }
                push(tail, output);
                output.extend((0..count).map(|_| Token::End));
            }
            _ => panic!("expected load_nif term uses only atom, list, and tuple values"),
        }
    }
    let mut output = Vec::new();
    push(&term, &mut output);
    output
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

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse apply_intercept_dispatch_test.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower load_nif fixture");
        assert!(
            function_body(&module, "direct_load_nif_badarg", 0)
                .iter()
                .any(|instruction| matches!(instruction, Instruction::CallExt { arity: 2, .. })),
            "direct fixture must retain a two-argument external call",
        );
        assert!(
            function_body(&module, "dynamic_apply", 3).iter().any(
                |instruction| match instruction {
                    Instruction::ApplyLast { arity: 3, .. } => true,
                    Instruction::CallExtOnly { arity: 3, dest } => {
                        module
                            .atom(dest.module)
                            .is_some_and(|atom| atom.as_str() == "erlang")
                            && module
                                .atom(dest.function)
                                .is_some_and(|atom| atom.as_str() == "apply")
                    }
                    _ => false,
                }
            ),
            "dynamic fixture must retain a tail apply call",
        );
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact load_nif fixture owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str) -> Vec<Token> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern load_nif fixture function");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected load_nif fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected load_nif fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected load_nif fixture")
                }
                _ => {}
            }
        }
        panic!("selected load_nif fixture exceeded its scheduler budget")
    }
}

#[test]
fn selected_load_nif_routes_match_otp() {
    let mut scenario = Scenario::new();
    assert_eq!(
        scenario.run("direct_load_nif_badarg"),
        expected_tokens(atom("badarg")),
    );
    assert_eq!(
        scenario.run("dynamic_load_nif_bad_lib"),
        expected_tokens(dynamic_bad_lib()),
    );
    assert_eq!(
        scenario.run("direct_load_nif_missing_class"),
        expected_tokens(EtfTerm::Tuple(vec![atom("load_failed"), atom("string")])),
    );

    let Some(otp) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; selected load_nif oracle excluded precisely");
        return;
    };
    assert_eq!(
        otp,
        concat!(
            "badarg\n",
            "{error,{bad_lib,\"load_nif/2 must be explicitly called from the NIF module. ",
            "It cannot be called through apply/3.\"}}\n",
            "{load_failed,string}\n",
        ),
    );
}
