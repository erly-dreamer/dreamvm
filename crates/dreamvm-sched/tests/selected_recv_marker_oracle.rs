//! Real-BEAM differential for the receive-marker timeout path.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "recv_marker_test";
const FUNCTION: &str = "recv_with_timeout";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse recv_marker_test.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower receive-marker fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact receive-marker fixture owner");
    (scheduler, owner)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_receive_marker_timeout_preserves_otp_result() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern(FUNCTION)
        .expect("intern receive-marker function");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let result = scheduler
        .run_entry(&entry)
        .expect("receive-marker timeout must run");
    assert!(
        matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == "timeout"),
        "receive-marker timeout must return timeout, got {result:?}",
    );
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
            _ => Err("selected receive-marker result is not one atom"),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_receive_marker_timeout_preserves_otp_result() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern(FUNCTION)
        .expect("intern receive-marker function");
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
                    .expect("selected receive-marker result is one atom");
                assert_eq!(visitor.0.as_deref(), Some("timeout"));
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected receive-marker fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected receive-marker fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected receive-marker fixture")
            }
            _ => {}
        }
    }
    panic!("selected receive-marker fixture exceeded its scheduler budget");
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
        "{{module,recv_marker_test}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [recv_marker_test:recv_with_timeout()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP receive-marker oracle");
    assert!(
        output.status.success(),
        "OTP receive-marker oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn receive_marker_timeout_matches_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; receive-marker oracle excluded precisely");
        return;
    };
    assert_eq!(output, "timeout\n");
}
