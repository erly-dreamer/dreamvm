#![cfg(feature = "beam")]

//! Real-BEAM differential for selected shallow `update_record` execution.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "update_record_test";
const DRIVE_BUDGET: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Atom(String),
    Small(i64),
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
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected update_record result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected update_record result has one portable shape"));
    visitor.0
}

fn point(x: i32, y: i32, z: i32) -> EtfTerm {
    EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("point")),
        EtfTerm::Integer(x),
        EtfTerm::Integer(y),
        EtfTerm::Integer(z),
    ])
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse update_record_test.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower record fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected record owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str, args: Vec<EtfTerm>) -> Vec<Token> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern record fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare canonical record arguments");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            entry,
            SpawnOpts::default(),
        );

        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected update_record fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected update_record fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected update_record fixture")
                }
                _ => {}
            }
        }
        panic!("selected update_record fixture did not finish")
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
        "{{module,update_record_test}} = code:load_abs(\"{}\"), \
         P = {{point,1,2,3}}, \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [update_record_test:shift_x_sum(P,4), \
          update_record_test:shift_xy_sum(P,4,5), \
          update_record_test:self_late(P,9), \
          update_record_test:literal_update(P), \
          update_record_test:compound_literal_update(P), \
          update_record_test:self_late(P,{{replacement,{{nested,19}}}})]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP update_record oracle");
    assert!(
        output.status.success(),
        "OTP update_record oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_update_record_matches_pinned_otp() {
    let mut scenario = Scenario::new();
    let input = point(1, 2, 3);
    assert_eq!(
        scenario.run("shift_x_sum", vec![input.clone(), EtfTerm::Integer(4)]),
        vec![Token::Small(523)]
    );
    assert_eq!(
        scenario.run(
            "shift_xy_sum",
            vec![input.clone(), EtfTerm::Integer(4), EtfTerm::Integer(5)],
        ),
        vec![Token::Small(573)]
    );
    assert_eq!(
        scenario.run("self_late", vec![input.clone(), EtfTerm::Integer(9)]),
        vec![Token::Small(1)]
    );
    assert_eq!(
        scenario.run("literal_update", vec![input.clone()]),
        vec![
            Token::BeginTuple(4),
            Token::Atom("point".to_owned()),
            Token::Atom("selected_update_record".to_owned()),
            Token::Small(2),
            Token::Small(3),
            Token::End,
        ]
    );

    assert_eq!(
        scenario.run("compound_literal_update", vec![input.clone()]),
        vec![
            Token::BeginTuple(4),
            Token::Atom("point".to_owned()),
            Token::BeginTuple(2),
            Token::Atom("selected_update_record".to_owned()),
            Token::BeginTuple(2),
            Token::Atom("nested".to_owned()),
            Token::Small(17),
            Token::End,
            Token::End,
            Token::Small(2),
            Token::Small(3),
            Token::End,
        ]
    );
    let compound_value = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("replacement")),
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("nested")),
            EtfTerm::Integer(19),
        ]),
    ]);
    assert_eq!(
        scenario.run("self_late", vec![input, compound_value]),
        vec![Token::Small(1)]
    );

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(
        otp,
        "523\n573\n1\n{point,selected_update_record,2,3}\n\
         {point,{selected_update_record,{nested,17}},2,3}\n1\n"
    );
}
