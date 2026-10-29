#![cfg(feature = "beam")]

//! Real-BEAM differential for selected `erlang:hibernate/0`.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};

use dreamvm_sched::{RunResult, SchedulerExitReason};

use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "hibernate_reclaim";

const DRIVE_BUDGET: usize = 200_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse hibernate_reclaim.beam");
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bifs).expect("lower hibernate fixture");
    let erlang = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("committed pinned OTP spawn/1 wrapper");
    let erlang = dreamvm_loader::parse_beam(erlang).expect("parse pinned erlang module");
    let erlang = lower(&erlang, &bifs).expect("lower pinned erlang module");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .expect("activate pinned erlang module");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact hibernate fixture owner");
    (scheduler, owner)
}

#[derive(Default)]
struct OkVisitor(bool);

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

fn assert_selected_ok(value: OwnedTerm) {
    let mut visitor = OkVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("selected hibernate probe returns one ok atom"));
    assert!(visitor.0, "selected hibernate probe visits the ok atom");
}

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
    let mut last_result = String::new();
    for _ in 0..DRIVE_BUDGET {
        let result = scheduler.run_one();
        last_result = format!("{result:?}");
        match result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                assert_selected_ok(value);
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected hibernate probe exited abnormally: {reason:?}")
            }
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if pid == entry => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                let reason = owned_to_etf(reason).expect("portable hibernate exception reason");
                let stacktrace =
                    owned_to_etf(stacktrace).expect("portable hibernate exception stacktrace");
                panic!("hibernate probe raised {class:?}: {reason:?}, stacktrace: {stacktrace:?}");
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected hibernate probe raised: {error:?}")
            }
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "hibernate child {pid:?} raised {class:?}: {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(pid, error) => panic!("hibernate child {pid:?} raised {error:?}"),
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected hibernate probe")
            }
            RunResult::Exited(pid, SchedulerExitReason::Abnormal(reason), _) => {
                panic!(
                    "hibernate child {pid:?} exits abnormally: {:?}",
                    owned_to_etf(reason)
                );
            }
            RunResult::Drained => {
                // The real fixture polls park status through receive-after.
                // Empty runnable work does not advance its live timer deadline.
                if let Some(until_timer) = scheduler.time_until_next_timer() {
                    let wait_ms = until_timer.as_millis().min(10) as u64;
                    if wait_ms != 0 {
                        scheduler.park_for_io_public(wait_ms);
                    }
                }
            }
            _ => {}
        }
    }
    let retained = scheduler.test_with_resident(&entry, |process| {
        (
            process.status.clone(),
            process.inbox.message_len(),
            process.inbox.signal_len(),
            process.has_staged_arrival(),
        )
    });
    panic!(
        "hibernate probe exceeded its scheduler budget: last={last_result}, exact entry={retained:?}, pending_traps={}",
        scheduler.has_pending_traps()
    );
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
