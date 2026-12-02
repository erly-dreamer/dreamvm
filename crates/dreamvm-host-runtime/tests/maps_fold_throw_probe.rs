//! Regression test for the maps:fold/3 user-module body + throw unwinding.
//!
//! supervisor:find_child_by_pid/2 uses a throw-out-of-fold pattern:
//!   try maps:fold(Fun, error, Db)
//!   catch throw:Child -> {ok, Child}
//!   end
//! and the supervisor's restart machinery depends on it returning correctly.
//!
//! The maps:fold/3 HO intercept was dropped in this session (BEAM-compat
//! win: funs that park on receive inside the fold no longer trip
//! apply_fun_interp_fault). This test pins the user-module body path:
//! preload `maps.beam`, call a probe that does a throw-out-of-fold, assert
//! the throw propagates correctly via the regular CallFun dispatch path
//! (not apply_fun).
//!
//! Historical context (see the original commit-message body): the prior
//! session hypothesised that the throw-out-of-fold pattern itself was the
//! supervisor wedge, blocking intercept removal. This probe (added to
//! disprove that hypothesis) showed the throw works correctly; the real
//! cause was that `maps.beam` wasn't preloaded in the supervisor test
//! fixture's gen_server VM setup, so the autoload fallback after the
//! intercept drop tripped on the missing code path. Fixed by preloading
//! `otp/maps.beam` in `build_supervisor_vm`.

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::VmIsolate;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

#[test]
fn maps_fold_with_throwing_fun_returns_thrown_term() {
    let mut vm = VmIsolate::new();
    // maps:fold/3 has no HO intercept any more; its body lives in
    // maps.beam, which runs against the native erts_internal:map_next/3
    // primitive. Preload the OTP module here so a code-path-free VmIsolate
    // can still dispatch the call.
    vm.load_bytes(
        dreamvm_test_support::fixtures::otp_fixture_bytes("maps")
            .expect("otp/maps fixture present"),
        "maps",
    )
    .expect("load otp/maps");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("maps_fold_throw_probe"),
        "maps_fold_throw_probe",
    )
    .expect("load probe");

    let result = selected_value::run_etf(&mut vm, "maps_fold_throw_probe", "run", &[])
        .expect("maps_fold_throw_probe:run/0 must complete");

    // Expected: {found, b, 2}
    let result = selected_value::into_etf(result);
    let EtfTerm::Tuple(elems) = &result else {
        panic!("expected 3-tuple {{found, b, 2}}, got {result:?}");
    };
    assert_eq!(elems.len(), 3, "expected 3-tuple, got {result:?}");
    match &elems[0] {
        EtfTerm::Atom(a) => assert_eq!(a.as_str(), "found"),
        _ => panic!("expected atom tag `found`, got {:?}", elems[0]),
    }
    match &elems[1] {
        EtfTerm::Atom(a) => assert_eq!(a.as_str(), "b"),
        _ => panic!("expected atom key `b`, got {:?}", elems[1]),
    }
    match &elems[2] {
        EtfTerm::SmallInteger(n) => assert_eq!(*n, 2),
        _ => panic!("expected integer value 2, got {:?}", elems[2]),
    }
}
