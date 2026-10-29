#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `get_tuple_element` projection.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term;

const FIXTURE: &str = "jit_ytuple";
const DRIVE_BUDGET: usize = 100_000;

#[derive(Default)]
struct SmallVisitor(Option<i64>);

impl OwnedTermVisitor for SmallVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Small(value) if self.0.replace(value).is_none() => Ok(()),
            _ => Err("unexpected selected tuple projection result"),
        }
    }
}

fn decode_small(value: OwnedTerm) -> i64 {
    let mut visitor = SmallVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected tuple fixture returns one small integer"));
    visitor.0.expect("selected tuple fixture visited one value")
}

fn list(values: impl IntoIterator<Item = Term>) -> Term {
    Term::List {
        elements: values.into_iter().collect(),
        tail: Box::new(Term::Nil),
    }
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse jit_ytuple.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower tuple fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected tuple owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, function: &str, argument: Term) -> i64 {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern tuple fixture function");
        let prepared = self
            .scheduler
            .prepare_selected_direct_entry(function, &[argument])
            .expect("prepare tuple operand under this VM");
        let entry = self.scheduler.spawn_activated_module(
            Arc::clone(&self.owner),
            prepared,
            SpawnOpts::default(),
        );

        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return decode_small(value);
                }
                RunResult::Exited(pid, reason, _) if pid == entry => {
                    panic!("selected tuple fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected tuple fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected tuple fixture")
                }
                _ => {}
            }
        }
        panic!("selected tuple fixture did not finish")
    }
}

fn tuple(value: i64) -> Term {
    Term::Tuple(vec![
        Term::Integer(i32::try_from(value).expect("fixture small value")),
        Term::SmallInteger(0),
    ])
}

fn firstsum_input() -> Term {
    list([tuple(2), tuple(3)])
}

fn keywalk_input() -> Term {
    list([tuple(2), Term::SmallInteger(7), tuple(3)])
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
        "{{module,jit_ytuple}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n\", \
         [jit_ytuple:firstsum([{{2,0}},{{3,0}}]), \
          jit_ytuple:keywalk([{{2,0}},7,{{3,0}}])]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP tuple oracle");
    assert!(
        output.status.success(),
        "OTP tuple oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_get_tuple_element_matches_pinned_otp_for_y_register_shapes() {
    let mut scenario = Scenario::new();
    assert_eq!(scenario.run("firstsum", firstsum_input()), 5);
    assert_eq!(scenario.run("keywalk", keywalk_input()), 5);

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp, "5\n5\n");
}
