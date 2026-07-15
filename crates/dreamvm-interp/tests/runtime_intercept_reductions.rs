//! Real-BEAM proof for the runtime-state intercept accounting seam.
//!
//! OTP 29's `binary_to_atom/1` is an Erlang wrapper around the `/2` C BIF.
//! DREAM serves both at the scheduler-owned runtime intercept, so a unit test
//! of the helper alone could miss a dispatch path that drops the wrapper cost.
//! This fixture brackets repeated calls with the BEAM-visible reduction count.

use dreamvm::{Term, Vm};
use dreamvm_term::ReprView;

const FIXTURE: &[u8] = include_bytes!("fixtures/runtime_intercept_reductions.beam");

#[test]
fn binary_to_atom_one_arity_retains_otp_wrapper_cost_from_real_beam() {
    let mut vm = Vm::new();
    vm.load_bytes(FIXTURE).expect("fixture loads");
    let iterations = 100_i64;
    let result = vm
        .run_scheduled(
            "runtime_intercept_reductions",
            "compare_binary_to_atom",
            &[
                Term::binary(b"runtime_intercept_reduction_atom".to_vec()),
                Term::int(iterations),
            ],
        )
        .expect("fixture runs");
    let ReprView::Tuple(parts) = result.view() else {
        panic!("expected {{One, Two}}, got {result:?}");
    };
    let (ReprView::Int(one), ReprView::Int(two)) = (parts[0].view(), parts[1].view()) else {
        panic!("reduction deltas must be integers: {result:?}");
    };

    // There are N recursive iterations plus the base-case conversion. The
    // `/1` wrapper adds two reductions per conversion, while this fixture's
    // explicit `/2` form needs one extra `move utf8` instruction per call.
    // The observable net slope is therefore roughly one reduction per call;
    // allow a few reductions for measurement-boundary bookkeeping.
    assert!(
        one - two >= iterations - 5,
        "binary_to_atom/1 must retain its two-reduction wrapper slope: one={one}, two={two}"
    );
}
