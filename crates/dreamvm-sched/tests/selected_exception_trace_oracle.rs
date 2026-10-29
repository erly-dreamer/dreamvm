#![cfg(feature = "beam")]

//! Selected `exception_from` producer-to-terminal differential.
//!
//! The committed OTP 29.0.5 fixture arms real local exception-trace match
//! actions. It proves innermost-to-outermost publication before a caught
//! handler continues and before an uncaught worker publishes its monitor
//! terminal. Error, throw, and exit classes each retain their exact value.

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};

const FIXTURE: &str = "selected_exception_trace";
const EXPECTED: &str = "exception_from_before_continuation_and_exit";

fn run_dream() -> String {
    // The loaded OTP lists wrapper delegates reverse/2 to this selected leaf.
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected exception-trace fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    // trace/3 is the genuine OTP erlang wrapper around the selected
    // erts_internal provider; the tracer also calls lists:reverse/1.
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP must be installed for the real wrapper oracle");
    scheduler.code_path_mut().add_pathz(
        otp.app_ebin("erts")
            .expect("pinned OTP preloaded module directory"),
    );
    scheduler.code_path_mut().add_pathz(
        otp.app_ebin("stdlib")
            .expect("pinned OTP lists module directory"),
    );
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected exception-trace owner");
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
                    .expect("selected exception-trace fixture returns an atom");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected exception-trace fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected exception-trace fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected exception tracing")
            }
            RunResult::Drained => {
                // Loaded OTP wrappers may be waiting for the canonical module
                // offload. An empty run queue is not a completed host read.
                scheduler.park_for_pending_trap(1);
            }
            _ => {}
        }
    }
    panic!("selected exception-trace fixture did not finish")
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
        "ok = logger:set_primary_config(level, none), \
         {{module,selected_exception_trace}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [selected_exception_trace:run()]), halt().",
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP selected exception-trace oracle");
    assert!(
        output.status.success(),
        "OTP selected exception-trace oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn exception_events_publish_before_caught_and_uncaught_terminals() {
    let dream = run_dream();
    assert_eq!(dream, EXPECTED);

    let Some(otp) = run_pinned_otp() else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), EXPECTED);
    assert_eq!(dream, otp.trim());
}
