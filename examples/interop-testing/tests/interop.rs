use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_interop_testing_example::RiskEngine;
use dreamvm_native::prelude::*;
use dreamvm_test::{LiveVm, Term, TestVmError, Vm, replay};

const CHECKOUT_GUARD: &str = include_str!("../beam/checkout_guard.erl");
const FACTORIAL_BEAM: &[u8] =
    include_bytes!("../../../crates/dreamvm-test-fixtures/fixtures/factorial.beam");

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("example names are valid atoms")
}

#[test]
fn erlang_module_calls_the_real_rust_service() -> Result<(), Box<dyn std::error::Error>> {
    // with_otp supplies the compiler and gen_server modules from an installed
    // OTP tree. It does not shell out to erlc or start a second VM.
    let vm = LiveVm::with_otp()?;
    vm.node()
        .spawn_typed_gen_server_blocking(atom("risk_engine"), RiskEngine)?;

    // Small protocol modules can be compiled and loaded directly in a test.
    // Keep larger application fixtures as committed .beam files instead.
    vm.load_erl(CHECKOUT_GUARD, Duration::from_secs(10))?;

    let approved = vm.eval_erl(
        "checkout_guard:decision(100, 0).",
        Duration::from_secs(2),
    )?;
    let reviewed = vm.eval_erl(
        "checkout_guard:decision(600, 1).",
        Duration::from_secs(2),
    )?;

    assert_eq!(approved, Term::atom(atom("approve")));
    assert_eq!(reviewed, Term::atom(atom("review")));
    Ok(())
}

#[test]
fn committed_beam_replays_otp_results() -> Result<(), Box<dyn std::error::Error>> {
    // This path is self-contained: the checked .beam image needs no OTP tree
    // because factorial does not call standard-library modules.
    let mut vm = Vm::new();
    vm.load_beam(FACTORIAL_BEAM)?;

    let oracle = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/factorial-oracle.toml");
    replay(&vm, "factorial", "fact", oracle)?;
    Ok(())
}

#[test]
fn missing_otp_reports_how_to_supply_it() {
    const CHILD: &str = "DREAM_INTEROP_TEST_WITHOUT_OTP";

    if std::env::var_os(CHILD).is_some() {
        let error = match LiveVm::with_otp() {
            Ok(_) => panic!("the isolated child unexpectedly found OTP"),
            Err(error) => error,
        };
        assert!(matches!(error, TestVmError::NoOtpRoot));
        assert!(error.to_string().contains("DREAM_OTP_ROOT"));
        assert!(error.to_string().contains("erl"));
        return;
    }

    // Environment variables are process-global, so prove the missing-toolchain
    // path in a child rather than racing another test's OTP discovery.
    let output = Command::new(std::env::current_exe().expect("current test executable"))
        .args(["--exact", "missing_otp_reports_how_to_supply_it"])
        .env(CHILD, "1")
        .env_remove("DREAM_OTP_ROOT")
        .env("PATH", "/nonexistent")
        .output()
        .expect("run isolated no-OTP check");

    assert!(
        output.status.success(),
        "no-OTP check failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
