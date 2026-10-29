#![cfg(feature = "beam")]

//! Real-BEAM differential for selected cons-cell deconstruction.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "cons_ops_test";
const DRIVE_BUDGET: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
enum Token {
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
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected cons result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected cons result has a portable scalar or tuple shape"));
    visitor.0
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse cons_ops_test.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower cons fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected cons owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str) -> Vec<Token> {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern cons fixture function");
        let argument = erly_etf::Term::List {
            elements: vec![erly_etf::Term::SmallInteger(7)],
            tail: Box::new(erly_etf::Term::SmallInteger(9)),
        };
        let entry_point = self
            .scheduler
            .prepare_selected_direct_entry(function, &[argument])
            .expect("prepare exact improper-list argument");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            entry_point,
            SpawnOpts::default(),
        );

        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected cons fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected cons fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected cons fixture")
                }
                _ => {}
            }
        }
        panic!("selected cons fixture did not finish")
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
        "{{module,cons_ops_test}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n\", \
         [cons_ops_test:head([7|9]), cons_ops_test:tail([7|9]), \
          cons_ops_test:head_and_tail([7|9])]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP cons oracle");
    assert!(
        output.status.success(),
        "OTP cons oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_get_hd_get_tl_and_get_list_match_pinned_otp() {
    let mut scenario = Scenario::new();
    assert_eq!(scenario.run("head"), vec![Token::Small(7)]);
    assert_eq!(scenario.run("tail"), vec![Token::Small(9)]);
    assert_eq!(
        scenario.run("head_and_tail"),
        vec![
            Token::BeginTuple(2),
            Token::Small(7),
            Token::Small(9),
            Token::End,
        ]
    );

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp, "7\n9\n{7,9}\n");
}
