#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `init_yregs` execution.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "guards";
const DRIVE_BUDGET: usize = 100_000;

#[derive(Default)]
struct SmallVisitor(Option<i64>);

impl OwnedTermVisitor for SmallVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Small(value) if self.0.replace(value).is_none() => Ok(()),
            _ => Err("unexpected selected init_yregs result"),
        }
    }
}

fn decode_small(value: OwnedTerm) -> i64 {
    let mut visitor = SmallVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected init_yregs fixture returns one small integer"));
    visitor
        .0
        .expect("selected init_yregs fixture visited one value")
}

fn run_dream() -> i64 {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse guards.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower guards fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected guards owner");
    let function = scheduler
        .atom_table()
        .intern("init_yregs_probe")
        .expect("intern init_yregs_probe function");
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
                return decode_small(value);
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected init_yregs fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected init_yregs fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected init_yregs fixture")
            }
            _ => {}
        }
    }
    panic!("selected init_yregs fixture did not finish")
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
         io:format(\"~0p~n\", [guards:init_yregs_probe()]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP init_yregs oracle");
    assert!(
        output.status.success(),
        "OTP init_yregs oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn selected_init_yregs_matches_pinned_otp() {
    assert_eq!(run_dream(), 41);

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp, "41\n");
}
