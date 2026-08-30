//! Real-BEAM differential for selected `erlang:hibernate/0`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

const FIXTURE: &str = "hibernate_reclaim";
#[cfg(feature = "term-heap-kernel-migration")]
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
#[test]
fn default_hibernate_fixture_preserves_zero_arity_behavior() {
    let (mut scheduler, owner) = scenario();
    let resume = scheduler
        .atom_table()
        .intern("resume3")
        .expect("intern hibernate dummy receiver");
    let parent = scheduler.spawn_activated_module(
        Arc::clone(&owner),
        EntryPoint {
            function: resume,
            args: vec![Term::nil()],
        },
        SpawnOpts::default(),
    );

    let queued = scheduler
        .atom_table()
        .intern("queued0")
        .expect("intern hibernate queued-message probe");
    let target = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function: queued,
            args: vec![Term::pid(parent)],
        },
        SpawnOpts::default(),
    );
    for name in ["start", "payload"] {
        let message = Term::atom(erly_symbols::Atom::known(name));
        assert!(
            scheduler.test_with_resident_ops(|residents| residents.send(&target, message)),
            "prequeue {name} for hibernate_reclaim:queued0/1",
        );
    }

    let mut result = None;
    for _ in 0..1_000 {
        match scheduler.run_one() {
            dreamvm_sched::RunResult::Exited(pid, _, value) if pid == target => {
                result = Some(value);
                break;
            }
            dreamvm_sched::RunResult::Exception(pid, error) if pid == target => {
                panic!("hibernate_reclaim:queued0/1 raised: {error:?}")
            }
            _ => {}
        }
    }
    let result = result.expect("hibernate_reclaim:queued0/1 must not wedge");
    assert!(
        matches!(
            result.view(),
            ReprView::Tuple(items)
                if items.len() == 3
                    && matches!(items[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "woke")
                    && matches!(items[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "hibernate0")
        ),
        "hibernate_reclaim:queued0/1 must resume and return its wake tuple, got {result:?}",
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
            return Err("hibernate probe result is not an atom");
        };
        if self.0 || atom.as_str() != "ok" {
            return Err("hibernate probe result is not exactly ok");
        }
        self.0 = true;
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_selected_ok(value: OwnedTerm) {
    let mut visitor = OkVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected hibernate probe returns one ok atom");
    assert!(visitor.0, "selected hibernate probe visits the ok atom");
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_hibernate_fixture_preserves_zero_arity_behavior() {
    let (mut scheduler, owner) = scenario();
    let probe = scheduler
        .atom_table()
        .intern("probe")
        .expect("intern hibernate probe");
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
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_selected_ok(value);
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected hibernate probe exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected hibernate probe raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected hibernate probe")
            }
            _ => {}
        }
    }
    panic!("selected hibernate probe exceeded its scheduler budget");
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
        "{{module,hibernate_reclaim}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [hibernate_reclaim:probe()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP hibernate oracle");
    assert!(
        output.status.success(),
        "OTP hibernate oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn hibernate_zero_contract_matches_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; hibernate oracle excluded precisely");
        return;
    };
    assert_eq!(output, "ok\n");
}
