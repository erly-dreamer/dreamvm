//! Real-BEAM differential for the retired `erlang:get_stacktrace/0` MFA.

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
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};

const FIXTURE: &str = "removed_get_stacktrace_probe";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

fn scenario() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse removed_get_stacktrace_probe.beam");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower removed-MFA fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact removed-MFA fixture owner");
    (scheduler, owner)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_dynamic_get_stacktrace_call_raises_undef() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern removed-MFA probe function");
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
        .expect("removed-MFA probe must catch undef");
    assert!(
        matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == "undef"),
        "dynamic erlang:get_stacktrace/0 must raise undef, got {result:?}",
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
            _ => Err("unexpected selected removed-MFA result family"),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_atom(value: OwnedTerm) -> String {
    let mut visitor = AtomVisitor::default();
    value
        .visit_consuming(&mut visitor)
        .expect("selected removed-MFA result is one atom");
    visitor.0.expect("selected result atom")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_dynamic_get_stacktrace_call_raises_undef() {
    let (mut scheduler, owner) = scenario();
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern removed-MFA probe function");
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
                assert_eq!(decode_atom(value), "undef");
                return;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected removed-MFA probe exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected removed-MFA probe leaked its exception: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected removed-MFA probe")
            }
            _ => {}
        }
    }
    panic!("selected removed-MFA probe exceeded its scheduler budget");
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
        "{{module,removed_get_stacktrace_probe}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [removed_get_stacktrace_probe:run()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP removed-MFA oracle");
    assert!(
        output.status.success(),
        "OTP removed-MFA oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn dynamic_get_stacktrace_call_matches_pinned_otp() {
    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; removed-MFA oracle excluded precisely");
        return;
    };
    assert_eq!(output, "undef\n");
}
