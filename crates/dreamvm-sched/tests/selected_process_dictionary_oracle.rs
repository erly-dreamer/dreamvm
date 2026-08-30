//! Real-BEAM differential for the selected seven-MFA process dictionary.

use std::process::Command;

#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ir::{DreamModule, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test_harness::Harness;

const FIXTURE: &str = "selected_process_dictionary";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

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
        "{{module,selected_process_dictionary}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [selected_process_dictionary:run()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP process-dictionary oracle");
    assert!(
        output.status.success(),
        "OTP process-dictionary oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_process_dictionary_matches_exact_otp_semantics() {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("process-dictionary fixture must load");
    let result = harness
        .run_scheduled(FIXTURE, "run", &[])
        .result
        .expect("default process-dictionary fixture must run");
    assert!(
        matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok"),
        "default process-dictionary fixture must return ok, got {result:?}",
    );
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; process-dictionary oracle excluded precisely");
        return;
    };
    assert_eq!(output, "ok\n");
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct AtomVisitor(Option<String>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for AtomVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Atom(atom) if self.0.is_none() => {
                self.0 = Some(atom.as_str().to_owned());
                Ok(())
            }
            _ => Err("selected process-dictionary result is not one atom"),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_process_dictionary_matches_exact_otp_semantics() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse process-dictionary fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower pdict fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact process-dictionary owner");
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern process-dictionary entry");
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
                let mut visitor = AtomVisitor::default();
                value
                    .visit_consuming(&mut visitor)
                    .expect("selected process-dictionary result is one atom");
                assert_eq!(visitor.0.as_deref(), Some("ok"));
                let Some(output) = run_pinned_otp() else {
                    eprintln!(
                        "pinned OTP unavailable; process-dictionary oracle excluded precisely"
                    );
                    return;
                };
                assert_eq!(output, "ok\n");
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected process-dictionary fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected process-dictionary fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected process-dictionary fixture")
            }
            _ => {}
        }
    }
    panic!("selected process-dictionary fixture exceeded its scheduler budget")
}
