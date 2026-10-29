#![cfg(feature = "beam")]

//! Real-BEAM differential for the selected `is_tagged_tuple` guard.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
use erly_etf::Term;
use erly_symbols::Atom;

const FIXTURE: &str = "guards";
const DRIVE_BUDGET: usize = 100_000;

#[derive(Default)]
struct SmallVisitor(Option<i64>);

impl OwnedTermVisitor for SmallVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Small(value) if self.0.replace(value).is_none() => Ok(()),
            _ => Err("unexpected selected tagged-tuple guard result"),
        }
    }
}

fn decode_small(value: OwnedTerm) -> i64 {
    let mut visitor = SmallVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected tagged-tuple fixture returns one small integer"));
    visitor
        .0
        .expect("selected tagged-tuple fixture visited one value")
}

struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse guards.beam");
        let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower guards fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected guards owner");
        Self { scheduler, owner }
    }

    fn run(&mut self, argument: Term) -> i64 {
        let function = self
            .scheduler
            .atom_table()
            .intern("tagged_tuple")
            .expect("intern tagged_tuple function");
        let prepared = self
            .scheduler
            .prepare_selected_direct_entry(function, &[argument])
            .expect("prepare selected tagged-tuple argument");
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
                    panic!("selected tagged-tuple fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!("selected tagged-tuple fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected tagged-tuple fixture")
                }
                _ => {}
            }
        }
        panic!("selected tagged-tuple fixture did not finish")
    }
}

fn tagged_tuple(tag: &str, values: impl IntoIterator<Item = Term>) -> Term {
    let mut fields = Vec::from([Term::Atom(Atom::known(tag))]);
    fields.extend(values);
    Term::Tuple(fields)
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
        "{{module,guards}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n\", \
         [guards:tagged_tuple({{selected_tag,41}}), \
          guards:tagged_tuple({{selected_tag,41,42}}), \
          guards:tagged_tuple({{other_tag,41}}), \
          guards:tagged_tuple(41)]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP tagged-tuple oracle");
    assert!(
        output.status.success(),
        "OTP tagged-tuple oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_is_tagged_tuple_matches_pinned_otp() {
    let mut scenario = Scenario::new();
    assert_eq!(
        scenario.run(tagged_tuple("selected_tag", [Term::SmallInteger(41)])),
        41
    );
    assert_eq!(
        scenario.run(tagged_tuple(
            "selected_tag",
            [Term::SmallInteger(41), Term::SmallInteger(42)]
        )),
        -3
    );
    assert_eq!(
        scenario.run(tagged_tuple("other_tag", [Term::SmallInteger(41)])),
        -3
    );
    assert_eq!(scenario.run(Term::SmallInteger(41)), -3);

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp, "41\n-3\n-3\n-3\n");
}
