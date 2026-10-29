#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `net_kernel` scalar value intercepts.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};

use dreamvm_sched::{RunResult, SchedulerExitReason};

use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "net_kernel_value_probe";

const DRIVE_BUDGET: usize = 100_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse net_kernel_value_probe.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower net-kernel fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact net-kernel fixture owner");
    (scheduler, owner)
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    BeginTuple(usize),
    Atom(String),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::Atom(atom) => Token::Atom(atom.as_str().to_owned()),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected net-kernel result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|error| match error {
            dreamvm_term::OwnedTermVisitFailure::Visitor(error) => panic!("{error}"),
            dreamvm_term::OwnedTermVisitFailure::Storage => panic!("projection storage exhausted"),
            dreamvm_term::OwnedTermVisitFailure::Projection => panic!("invalid owned projection"),
            dreamvm_term::OwnedTermVisitFailure::Resource => panic!("unexpected resource"),
            dreamvm_term::OwnedTermVisitFailure::PrivateTerm => panic!("unexpected private term"),
            dreamvm_term::OwnedTermVisitFailure::MagicReferenceSave(_) => {
                panic!("unexpected magic reference publication failure")
            }
        });
    visitor.0
}

#[test]
fn selected_net_kernel_value_intercepts_preserve_otp_shapes() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern net-kernel probe function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_eq!(
                    decode(value),
                    vec![
                        Token::BeginTuple(2),
                        Token::Atom("ignored".to_owned()),
                        Token::Atom("true".to_owned()),
                        Token::End,
                    ],
                );
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected net-kernel probe exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected net-kernel probe raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected net-kernel probe")
            }
            _ => {}
        }
    }
    panic!("selected net-kernel probe exceeded its scheduler budget");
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
        "{{module,net_kernel_value_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [net_kernel_value_probe:run()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP net-kernel oracle");
    assert!(
        output.status.success(),
        "OTP net-kernel oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn net_kernel_value_intercepts_match_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; net-kernel oracle excluded precisely");
        return;
    };
    assert_eq!(output, "{ignored,true}\n");
}
