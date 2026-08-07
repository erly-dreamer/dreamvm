//! Erlang-and-Rust interop tests sharing one DREAM VM.
//!
//! Each test picks the cheapest harness for what it checks.
//! `LiveVm::with_otp` compiles and loads the small `checkout_guard.erl` in
//! memory, then drives the typed Rust `RiskEngine` service (`src/lib.rs`)
//! through a real `gen_server:call`. The committed-`factorial.beam` test
//! loads a checked fixture into a plain `Vm` and replays results captured
//! from OTP against `fixtures/factorial-oracle.toml`, so reference bytes are
//! not produced by the VM under test. A third test strips every OTP
//! discovery path and asserts `TestVmError::NoOtpRoot`.
//!
//! See `README.md` (`LiveVm` versus `Vm`) and
//! `docs/reference/rust-sdk/acceptance.md`.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_interop_testing_example::RiskEngine;
use dreamvm_native::prelude::*;
use dreamvm_test::{LiveVm, Term, TestVmError, Vm as TestVm, replay};

const CHECKOUT_GUARD: &str = include_str!("../beam/checkout_guard.erl");
const FACTORIAL_BEAM: &[u8] =
    include_bytes!("../../../crates/dreamvm-test-fixtures/fixtures/factorial.beam");

#[test]
fn erlang_module_calls_the_real_rust_service() -> Result<(), Box<dyn std::error::Error>> {
    // with_otp supplies the compiler and gen_server modules from an installed
    // OTP tree. It does not shell out to erlc or start a second VM.
    let vm = LiveVm::with_otp()?;
    vm.node().spawn_service_blocking(
        ServiceSpec::typed(|| RiskEngine).registered(atom("risk_engine")),
    )?;

    // Small protocol modules can be compiled and loaded directly in a test.
    // Keep larger application fixtures as committed .beam files instead.
    vm.load_erl(CHECKOUT_GUARD, Duration::from_secs(10))?;

    let approved = vm.eval_erl("checkout_guard:decision(100, 0).", Duration::from_secs(2))?;
    let reviewed = vm.eval_erl("checkout_guard:decision(600, 1).", Duration::from_secs(2))?;

    assert_eq!(approved, Term::atom(atom("approve")));
    assert_eq!(reviewed, Term::atom(atom("review")));
    Ok(())
}

#[test]
fn committed_beam_replays_otp_results() -> Result<(), Box<dyn std::error::Error>> {
    // This path is self-contained: the checked .beam image needs no OTP tree
    // because factorial does not call standard-library modules.
    let mut vm = TestVm::new();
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
