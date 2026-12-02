//! Execute an ETS fold callback containing a zero-timeout receive.
//!
//! The callback returns values in reverse traversal order. A zero timeout
//! need not park; the scheduler's positive-timeout fixture covers the actual
//! callback wait and retained export-argument span on resumption.

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::{CodePath, VmIsolate};
use dreamvm_test::toolchain::OtpInstallation;
#[path = "support/selected_value.rs"]
mod selected_value;

#[test]
fn ets_foldl_zero_timeout_callback_returns_each_value() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin directories"),
    ));

    // lists.beam is needed for lists:seq/2 and lists:foreach/2 called from
    // fold_with_after_zero/0 during table setup.
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("otp/lists"),
        "lists",
    )
    .expect("otp/lists must load");

    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("ets_foldl_receive_park_test"),
        "ets_foldl_receive_park_test",
    )
    .expect("ets_foldl_receive_park_test.beam must load");

    let result = selected_value::run_etf(
        &mut vm,
        "ets_foldl_receive_park_test",
        "fold_with_after_zero",
        &[],
    )
    .expect("the ETS fold callback with receive after zero completes");

    // Expected: [50, 40, 30, 20, 10] as a proper list.
    // ordered_set walks keys 1..5 in ascending order; each [Val | Acc]
    // prepend reverses the fold, yielding [50, 40, 30, 20, 10].
    let got = selected_value::int_list(result);
    assert_eq!(
        got,
        vec![50, 40, 30, 20, 10],
        "fold_with_after_zero/0 returned {got:?}; expected [50,40,30,20,10]. \
         Each callback executes receive after zero."
    );
}
