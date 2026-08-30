//! Real-BEAM differential for selected `erlang:hibernate/3`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "hibernate_reclaim";
const DRIVE_BUDGET: usize = 200_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse hibernate_reclaim.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower hibernate fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact hibernate fixture owner");
    (scheduler, owner)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assert_ok(value: dreamvm_term::Term) {
    assert!(
        matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok"),
        "hibernate_reclaim:probe3/0 returned {value:?}",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct OkVisitor(bool);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for OkVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let OwnedTermVisitEvent::Atom(atom) = event else {
            return Err("hibernate/3 result is not an atom");
        };
        if self.0 || atom.as_str() != "ok" {
            return Err("hibernate/3 result is not exactly ok");
        }
        self.0 = true;
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_ok(value: OwnedTerm) {
    let mut visitor = OkVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected hibernate/3 returns one ok atom");
    assert!(visitor.0, "selected hibernate/3 visits the ok atom");
}

#[test]
fn dream_hibernate_three_preserves_ordered_args_and_queued_wake() {
    let (mut scheduler, owner) = scenario();
    let probe = scheduler
        .atom_table()
        .intern("probe3")
        .expect("intern hibernate/3 probe");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function: probe,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..DRIVE_BUDGET {
        match scheduler.run_one() {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            RunResult::Exited(pid, _, value) if pid == entry => {
                assert_ok(value);
                return;
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_ok(value);
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("hibernate_reclaim:probe3/0 exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("hibernate_reclaim:probe3/0 raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving hibernate/3 probe")
            }
            _ => {}
        }
    }
    panic!("hibernate_reclaim:probe3/0 exceeded its scheduler budget");
}

#[test]
fn hibernate_three_contract_matches_pinned_otp() {
    let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
        eprintln!("pinned OTP unavailable; hibernate/3 oracle excluded precisely");
        return;
    };
    let erl = otp.root().join("bin/erl");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,hibernate_reclaim}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [hibernate_reclaim:probe3()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP hibernate/3 oracle");
    assert!(
        output.status.success(),
        "OTP hibernate/3 oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "ok\n");
}
