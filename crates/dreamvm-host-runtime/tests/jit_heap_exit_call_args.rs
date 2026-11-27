//! Recursive calls preserve the original argument across resident construction and collection.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::core_vm::{CodePath, VmIsolate};
use dreamvm_test::toolchain::OtpInstallation;
#[path = "support/selected_value.rs"]
mod selected_value;

fn check(len: i64) {
    let mut vm = VmIsolate::new();
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("jit_heap_exit_call_args"),
        "jit_heap_exit_call_args",
    )
    .expect("jit_heap_exit_call_args.beam must load");

    // The lengths retain the original deep recursive construction shapes.
    // Their large passes build many tuples and cons cells beyond the ordinary
    // 233-word initial heap. Repeating a full pass makes its predecessor's
    // result collectible while calls still preserve their original arguments.
    // A second scheduled call also reuses the same loaded module literal owner
    // after the first process and its result roots have retired.
    for _ in 0..2 {
        let result =
            selected_value::run_i64(&mut vm, "jit_heap_exit_call_args", "check", &[2, len])
                .expect("check/2 must not fail");
        assert_eq!(
            selected_value::atom(&result),
            Some("ok"),
            "every element must remain exactly single-wrapped across recursive calls and collection"
        );
    }
}

#[test]
fn recursive_heap_checks_preserve_call_arguments() {
    check(1023);
}

#[test]
fn recursive_heap_checks_preserve_call_arguments_at_varied_lengths() {
    // Retain the original short and deep list shapes at cons and tuple sites.
    for len in [3, 17, 255, 4097] {
        check(len);
    }
}
