//! Recursive external calls preserve their staged arguments during scheduled BEAM execution.

use dreamvm::Vm;
#[path = "support/selected_value.rs"]
mod selected_value;

fn load_and_warm() -> Vm {
    let mut vm = Vm::new();
    // The fixture calls genuine OTP wrappers through the ordinary code path.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_recursion_callout_leaf",
    ))
    .expect("jit_recursion_callout_leaf.beam must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "jit_recursion_callout_ext",
    ))
    .expect("jit_recursion_callout_ext.beam must load");

    // Exercise repeated calls and allocation pressure through the scheduler.
    let warm = selected_value::run_i64(&vm, "jit_recursion_callout_ext", "warm", &[64])
        .expect("warm/1 must not fail");
    assert_eq!(
        selected_value::atom(&warm),
        Some("ok"),
        "warmup must complete"
    );
    vm
}

fn run_len(vm: &mut Vm, len: i64) {
    let r = selected_value::run_i64(vm, "jit_recursion_callout_ext", "run", &[len])
        .expect("run/1 must not fail");
    assert_eq!(
        selected_value::small(&r),
        Some(len),
        "every element must be exactly {{tag, x}} so run/1 counts all {len} of \
         them; a {{bug, E}} or short count means the recursion call-out's \
         cross-module argument was clobbered (the hexstr/io_lib:format miscompile)"
    );
}

// Exercise repeated calls and allocation pressure through the scheduler.
#[test]
fn recursion_callout_ext_results_match_interpreter() {
    let mut vm = load_and_warm();
    for len in [3_i64, 17, 255, 4097] {
        run_len(&mut vm, len);
    }
}
