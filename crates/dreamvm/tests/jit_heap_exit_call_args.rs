//! Scheduled BEAM execution preserves call arguments across heap checks and recursive calls.

use dreamvm::{CodePath, Vm};
use dreamvm_test_toolchain::OtpInstallation;
#[path = "support/selected_value.rs"]
mod selected_value;

fn check(rounds: i64, len: i64) {
    let mut vm = Vm::new();
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_heap_exit_call_args",
    ))
    .expect("jit_heap_exit_call_args.beam must load");

    // Exercise the same call paths before the longer allocation workload.
    let warm = selected_value::run_i64(&vm, "jit_heap_exit_call_args", "warm", &[64])
        .expect("warm/1 must not fail");
    assert_eq!(
        selected_value::atom(&warm),
        Some("ok"),
        "warmup must complete"
    );

    // Long homogeneous runs under natural GC pressure. Any element that is
    // not exactly single-wrapped surfaces as {bug, Index, Element}.
    let r = selected_value::run_i64(&vm, "jit_heap_exit_call_args", "check", &[rounds, len])
        .expect("check/2 must not fail");
    assert_eq!(
        selected_value::atom(&r),
        Some("ok"),
        "every wrapped element must be exactly single-wrapped; a {{bug, I, E}} \
         result means a heap-exit resume corrupted a call argument (the \
         dialyzer erl_types t_atom double-wrap miscompile)"
    );
}

#[test]
fn heap_exit_resume_preserves_call_arguments() {
    check(400, 1023);
}

#[test]
fn heap_exit_resume_preserves_call_arguments_small_heap_sizes() {
    // Different lengths shift which instruction offset the heap check fails
    // at; sweep a few to cover cons-site and tuple-site shortfalls.
    for len in [3, 17, 255, 4097] {
        check(40, len);
    }
}
