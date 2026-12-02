//! #135: nested HO BIF stack regression pin.
//!
//! Before #135, `Process.pending_apply_fun` was a single `Option` slot.  A
//! nested HO BIF call (outer `ets:foldl` whose closure calls inner `ets:foldl`)
//! would overwrite the outer continuation when the inner fold installed its
//! own -- producing a wrong result or a crash at the second outer iteration.
//!
//! After #135, `pending_apply_fun` is a `Vec<PendingApplyFun>` (LIFO stack):
//! the inner fold pushes its entry on top of the outer's; the inner sentinel
//! pop removes only the inner entry; the outer entry survives below it. Both
//! folds complete correctly.
//!
//! ## Shape
//!
//! `nested_ho_bif_test:nested_foldl/0`:
//!   OuterTab = ordered_set {1,10}, {2,20}, {3,30}
//!   InnerTab = ordered_set {a,1}, {b,2}, {c,3}  (InnerSum = 6)
//!
//!   ets:foldl(fun({_, OutVal}, OuterAcc) ->
//!       InnerSum = ets:foldl(fun({_,V}, Acc) -> Acc+V end, 0, InnerTab),
//!       [OutVal * InnerSum | OuterAcc]
//!   end, [], OuterTab)
//!
//! Traversal order (ordered_set, ascending keys 1..3):
//!   {1,10}: 10*6=60  -> [60]
//!   {2,20}: 20*6=120 -> [120, 60]
//!   {3,30}: 30*6=180 -> [180, 120, 60]
//!
//! ## OTP verification (the pinned OTP)
//!
//!   erl -noshell -eval \
//!     "OT=ets:new(o,[ordered_set]),IT=ets:new(i,[ordered_set]),
//!      [ets:insert(OT,{K,V})||{K,V}<-[{1,10},{2,20},{3,30}]],
//!      [ets:insert(IT,{K,V})||{K,V}<-[{a,1},{b,2},{c,3}]],
//!      R=ets:foldl(
//!          fun({_,OV},OA)->
//!              IS=ets:foldl(fun({_,IV},IA)->IA+IV end,0,IT),
//!              [OV*IS|OA]
//!          end,[],OT),
//!      io:format(\"~p~n\",[R]),halt(0)."
//!   % [180,120,60]

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::{CodePath, VmIsolate};
use dreamvm_test::toolchain::OtpInstallation;
#[path = "support/selected_value.rs"]
mod selected_value;

#[test]
fn nested_foldl_inner_outer_both_complete() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin directories"),
    ));

    // lists.beam is needed for lists:foreach/2 used in table setup.
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("otp/lists"),
        "lists",
    )
    .expect("otp/lists must load");

    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("nested_ho_bif_test"),
        "nested_ho_bif_test",
    )
    .expect("nested_ho_bif_test.beam must load");

    let result = selected_value::run_etf(&mut vm, "nested_ho_bif_test", "nested_foldl", &[])
        .expect(
            "nested_foldl/0 must complete: if it crashes, the nested ets:foldl \
             is clobbering the outer continuation (pre-#135 single-slot bug)",
        );

    // Expected: [180, 120, 60] as a proper list.
    // ordered_set outer: keys 1,2,3 ascending; each [OutVal*InnerSum | Acc]
    // prepends so final order is [180, 120, 60].
    let got = selected_value::int_list(result);
    assert_eq!(
        got,
        vec![180, 120, 60],
        "nested_foldl/0 returned {got:?}; expected [180, 120, 60]. \
         If wrong, the inner ets:foldl is clobbering the outer continuation."
    );
}

#[test]
fn foldr_uses_the_selected_parked_call_fun_continuation() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let mut vm = VmIsolate::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("OTP ebin directories"),
    ));

    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("otp/lists"),
        "lists",
    )
    .expect("otp/lists must load");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("nested_ho_bif_test"),
        "nested_ho_bif_test",
    )
    .expect("nested_ho_bif_test.beam must load");

    let result = selected_value::run_etf(&mut vm, "nested_ho_bif_test", "foldr_receive_park", &[])
        .expect("foldr_receive_park/0 must complete through the selected scheduler");

    assert_eq!(
        selected_value::int_list(result),
        vec![10, 20, 30],
        "ordered_set foldr must visit keys in descending order and resume every callback"
    );
}
