use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;
use dreamvm_test::{LiveVm, OwnedTerm, TestVmError, Vm, otp_app_ebin, otp_root};

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test value is a portable small integer")
}

#[test]
fn with_otp_lazy_loads_an_otp_callee_or_skips() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!(
                "SKIP with_otp_lazy_loads_an_otp_callee_or_skips: no OTP \
                 toolchain (set DREAMVM_OTP_ROOT or put `erl` on PATH)"
            );
            return;
        }
        Err(e) => panic!("unexpected error resolving OTP: {e}"),
    };

    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes("sieve"))
        .expect("sieve.beam must load");

    let got = vm
        .call("sieve", "run", &[small(10)])
        .expect("sieve:run(10) must succeed once lists:seq lazy-loads from OTP");

    assert_eq!(
        vm.decode::<Vec<i64>>(&got)
            .expect("sieve:run/1 returns a proper list"),
        vec![2, 3, 5, 7],
        "sieve:run(10) = [2, 3, 5, 7]"
    );
}

#[test]
fn otp_discovery_finds_applications_without_versioned_paths() {
    let root = match otp_root() {
        Ok(root) => root,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP otp discovery test: no OTP installation available");
            return;
        }
        Err(error) => panic!("unexpected OTP discovery error: {error}"),
    };

    let stdlib = otp_app_ebin("stdlib").expect("selected OTP must contain stdlib");
    assert!(stdlib.starts_with(root.join("lib")));
    assert!(stdlib.join("lists.beam").is_file());

    let error = otp_app_ebin("dreamvm_missing_otp_application")
        .expect_err("a missing application must return a typed error");
    assert!(matches!(
        error,
        TestVmError::NoOtpApplication { app, root: error_root }
            if app == "dreamvm_missing_otp_application" && error_root == root
    ));
}

#[test]
fn missing_otp_reports_how_to_supply_it() {
    const CHILD: &str = "DREAM_TEST_WITHOUT_OTP_CHILD";

    if std::env::var_os(CHILD).is_some() {
        let error = match LiveVm::with_otp() {
            Ok(_) => panic!("the isolated child unexpectedly found OTP"),
            Err(error) => error,
        };
        assert!(matches!(error, TestVmError::NoOtpRoot));
        assert!(error.to_string().contains("DREAMVM_OTP_ROOT"));
        assert!(error.to_string().contains("erl"));
        return;
    }

    // Environment variables are process-global, so prove the missing-toolchain
    // path in an isolated child process rather than racing other OTP tests.
    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    command
        .args([
            "--exact",
            "embedded_vm_otp::missing_otp_reports_how_to_supply_it",
        ])
        .env(CHILD, "1")
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_OTP_ROOT")
        .env("PATH", "/nonexistent");
    let output = output_bounded(&mut command, Duration::from_secs(30));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "no-OTP check failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "expected isolated child test to run 1 test:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
