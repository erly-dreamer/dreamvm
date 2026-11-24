use dreamvm_test::{OwnedTerm, TestVmError, Vm, otp_app_ebin, otp_root};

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
                 toolchain (set DREAM_OTP_ROOT or put `erl` on PATH)"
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
