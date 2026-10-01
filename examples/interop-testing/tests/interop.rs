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
use dreamvm_test::{LiveVm, TestVmError, Vm as TestVm, replay};

const CHECKOUT_GUARD: &str = include_str!("../beam/checkout_guard.erl");
const FACTORIAL_BEAM: &[u8] =
    include_bytes!("../../../crates/dreamvm-test-fixtures/fixtures/factorial.beam");

/// How long to wait for `load_erl`. This runs the Erlang compiler inside the
/// VM, so it is seconds of real work rather than milliseconds, and it is the
/// deadline worth thinking about.
const COMPILE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for one `eval_erl` round trip. The guard function is
/// arithmetic and a `gen_server:call`; this is headroom, not a measurement.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Multiply a deadline by [`timeout_scale`].
fn scaled(base: Duration) -> Duration {
    base.mul_f64(timeout_scale())
}

/// How much slower this build and this machine are than the release build on an
/// idle host that the deadlines above are written for.
///
/// Both deadlines guard BEAM code running inside the embedded VM, so an
/// unoptimized build pays for an unoptimized interpreter on all of it, and
/// `cargo test` builds in debug by default -- exactly the profile a reader
/// following the README runs.
///
/// The margin here is comfortable rather than thin: narrowing the scale until
/// the test fails puts `load_erl` between 0.5s and 1.0s in a debug build, so
/// the compile deadline has more than ten times the room it needs. That is a
/// property of this module, not of the pattern. `checkout_guard.erl` is a few
/// lines through the Erlang compiler, where `calling-beam` drives the much
/// heavier Elixir compiler and measured a 1.03x margin on the same shape of
/// bare constant. The scale is here so both examples describe their work the
/// same way, and so a slower machine or a larger module has a knob.
///
/// The default tracks the build, which is knowable here, and
/// `DREAM_EXAMPLE_TIMEOUT_SCALE` (a positive multiplier) covers the load, which
/// is not. Raise it rather than editing the constants, so the numbers above
/// keep describing the work instead of the worst environment anyone has run
/// this in.
fn timeout_scale() -> f64 {
    std::env::var("DREAM_EXAMPLE_TIMEOUT_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(if cfg!(debug_assertions) { 6.0 } else { 1.0 })
}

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
    vm.load_erl(CHECKOUT_GUARD, scaled(COMPILE_TIMEOUT))?;

    let approved = vm.eval_erl("checkout_guard:decision(100, 0).", scaled(CALL_TIMEOUT))?;
    let reviewed = vm.eval_erl("checkout_guard:decision(600, 1).", scaled(CALL_TIMEOUT))?;

    assert_eq!(approved.as_portable_atom(), Some(&atom("approve")));
    assert_eq!(reviewed.as_portable_atom(), Some(&atom("review")));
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
