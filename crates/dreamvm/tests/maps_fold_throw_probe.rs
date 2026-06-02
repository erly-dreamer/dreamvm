//! Probe for the maps:fold/3 intercept-drop wedge.
//!
//! supervisor:find_child_by_pid/2 uses a throw-out-of-fold pattern:
//!   try maps:fold(Fun, error, Db)
//!   catch throw:Child -> {ok, Child}
//!   end
//!
//! Dropping the maps:fold/3 HO intercept regresses the c4/g1d supervisor
//! tests with `restart_timeout`. The throw-out-of-fold pattern is the
//! suspected wedge. This test isolates the pattern at the fold level
//! with no gen_server / supervisor / autoload around it.
//!
//! With the intercept IN PLACE (today's posture): the test runs against
//! the apply_fun-bound HO BIF. The throw unwinds via the apply_fun
//! return path. We assert {found, b, 2}.
//!
//! Reproducing the wedge: drop the `("fold", 3)` arm from
//! `crates/dreamvm-bif-maps::HoBifTable::dispatch` (and the matching
//! HO_BIF_REGISTRY entry), rerun this test. If it returns {found, b, 2}
//! the wedge is NOT the throw-out-of-fold pattern (look at the
//! supervisor's broader restart machinery -- crash_report, error
//! propagation, etc). If it times out / wedges, the throw IS the issue.

use dreamvm::Vm;
use dreamvm_term::Repr;

#[test]
fn maps_fold_with_throwing_fun_returns_thrown_term() {
    let mut vm = Vm::new();
    // Preload maps.beam from the pinned OTP fixture set so the user-module
    // body of maps:fold/3 is dispatchable. Without the HO intercept the
    // call goes to autoload, which fails in a code-path-free Vm.
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("maps").expect("otp/maps fixture present"),
    )
    .expect("load otp/maps");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "maps_fold_throw_probe",
    ))
    .expect("load probe");

    let result = vm
        .run_scheduled("maps_fold_throw_probe", "run", &[])
        .expect("maps_fold_throw_probe:run/0 must complete");

    // Expected: {found, b, 2}
    let Repr::Tuple(elems) = &result.0 else {
        panic!("expected 3-tuple {{found, b, 2}}, got {result:?}");
    };
    assert_eq!(elems.len(), 3, "expected 3-tuple, got {result:?}");
    match &elems[0].0 {
        Repr::Atom(a) => assert_eq!(a.atom().as_str(), "found"),
        _ => panic!("expected atom tag `found`, got {:?}", elems[0]),
    }
    match &elems[1].0 {
        Repr::Atom(a) => assert_eq!(a.atom().as_str(), "b"),
        _ => panic!("expected atom key `b`, got {:?}", elems[1]),
    }
    match &elems[2].0 {
        Repr::Int(n) => assert_eq!(*n, 2),
        _ => panic!("expected integer value 2, got {:?}", elems[2]),
    }
}
