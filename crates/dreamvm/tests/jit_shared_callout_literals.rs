//! Shared recursive call-outs retain exact literal values during scheduled BEAM execution.

use dreamvm::Vm;
#[path = "support/selected_value.rs"]
mod selected_value;

fn check(rounds: i64, len: i64) {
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

    // Exercise repeated calls and allocation pressure through the scheduler.
    let warm = selected_value::run_i64(&vm, "jit_shared_callout_literals", "warm", &[64])
        .expect("warm/1 must not fail");
    assert_eq!(
        selected_value::atom(&warm),
        Some("ok"),
        "warmup must complete"
    );

    // Exercise repeated calls and allocation pressure through the scheduler.
    let r = selected_value::run_i64(&vm, "jit_shared_callout_literals", "check", &[rounds, len])
        .expect("check/2 must not fail");
    assert_eq!(
        selected_value::atom(&r),
        Some("ok"),
        "every wrapped element must be exactly {{tag, marker, leaf, done}}; a \
         {{bug, I, E}} result means a shared recursion call-out's pinned literals \
         were freed while its baked code still referenced them (the dialyzer \
         erl_types `#c{{}}` use-after-free)"
    );
}

#[test]
fn shared_recursion_call_out_literals_survive() {
    check(400, 1023);
}

#[test]
fn shared_recursion_call_out_literals_survive_small_heap_sizes() {
    // Exercise repeated calls and allocation pressure through the scheduler.
    for len in [3, 17, 255, 4097] {
        check(40, len);
    }
}
