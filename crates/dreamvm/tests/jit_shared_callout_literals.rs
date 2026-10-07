//! Two recursive callers preserve the same module literal roots across construction and collection.

use dreamvm::Vm;
#[path = "support/selected_value.rs"]
mod selected_value;

fn check(len: i64) {
    let mut vm = Vm::new();
    // The fixture calls genuine OTP wrappers through the ordinary code path.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_shared_callout_literals",
    ))
    .expect("jit_shared_callout_literals.beam must load");

    // The lengths retain the original deep recursive construction shapes.
    // Their large passes build many tuples and cons cells beyond the ordinary
    // 233-word initial heap. Repeating a full pass makes its predecessor's
    // result collectible while calls still preserve their original arguments.
    // A second scheduled call also reuses the same loaded module literal owner
    // after the first process and its result roots have retired.
    for _ in 0..2 {
        let result =
            selected_value::run_i64(&vm, "jit_shared_callout_literals", "check", &[2, len])
                .expect("check/2 must not fail");
        assert_eq!(
            selected_value::atom(&result),
            Some("ok"),
            "both recursive callers must preserve every exact {{tag, marker, leaf, done}} tuple"
        );
    }
}

#[test]
fn shared_recursive_calls_preserve_literal_roots() {
    check(1023);
}

#[test]
fn shared_recursive_calls_preserve_literal_roots_at_varied_lengths() {
    // Retain the original short and deep list shapes for both callers.
    for len in [3, 17, 255, 4097] {
        check(len);
    }
}
