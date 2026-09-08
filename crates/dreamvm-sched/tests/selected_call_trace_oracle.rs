//! Selected call-trace producer-to-consumer differential.
//!
//! The committed OTP 29.0.5 fixtures compile nonempty local match programs,
//! enable arity-only call tracing, and send a marker as each patterned body's
//! first observable action. Local, tail, fun, higher-order, apply, external
//! BEAM, static BIF, and process-intercept entries must all publish their call
//! event before the body under the exact activated execution owner.

#![cfg(feature = "term-heap-kernel-migration")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};

const FIXTURE: &str = "selected_call_trace";
const PEER_FIXTURE: &str = "selected_call_trace_peer";
const EXPECTED: &str = "all_call_entries_before_body";

fn run_dream() -> String {
    let peer_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(PEER_FIXTURE))
        .expect("parse selected call-trace peer fixture");
    let peer: DreamModule = lower(&peer_repr, &BifTable::new()).expect("lower peer fixture");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected call-trace fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    scheduler
        .activate_portable_module(Arc::new(peer))
        .expect("activate exact selected call-trace peer owner");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected call-trace owner");
    let function = scheduler.atom_table().intern("run").expect("intern run/0");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return value
                    .as_portable_atom()
                    .map(|atom| atom.as_str().to_owned())
                    .expect("selected call-trace fixture returns an atom");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected call-trace fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected call-trace fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected call tracing")
            }
            _ => {}
        }
    }
    panic!("selected call-trace fixture did not finish")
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
    let peer_fixture = dreamvm_test_fixtures::fixture_path(PEER_FIXTURE);
    let peer_stem = peer_fixture.with_extension("");
    let eval = format!(
        "{{module,selected_call_trace_peer}} = code:load_abs(\"{}\"), \
         {{module,selected_call_trace}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [selected_call_trace:run()]), halt().",
        peer_stem.display(),
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP selected call-trace oracle");
    assert!(
        output.status.success(),
        "OTP selected call-trace oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn compiled_call_patterns_publish_before_every_accepted_callee_body() {
    let dream = run_dream();
    assert_eq!(dream, EXPECTED);

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), EXPECTED);
    assert_eq!(dream, otp.trim());
}
