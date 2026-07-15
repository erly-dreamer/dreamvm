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

#[test]
fn code_all_loaded_charges_the_registry_entries_scanned_from_real_beam() {
    const EXTRA_FIXTURES: [&str; 8] = [
        "arith",
        "compare",
        "cons_ops_test",
        "factorial",
        "guards",
        "jump_test",
        "map_ops_test",
        "put_record_test",
    ];
    const ITERATIONS: i64 = 20;

    let measure = |extra_fixtures: &[&str]| -> i64 {
        let mut vm = Vm::new();
        vm.load_bytes(FIXTURE).expect("fixture loads");
        let mut modules = Term::nil();
        for name in extra_fixtures.iter().rev() {
            let module = Term::atom(
                erly_symbols::Atom::from_utf8(name.as_bytes()).expect("fixture module atom"),
            );
            let beam = Term::binary(dreamvm_test_fixtures::fixture_bytes(name).to_vec());
            modules = Term::cons(Term::tuple(vec![module, beam]), modules);
        }
        let result = vm
            .run_scheduled(
                "runtime_intercept_reductions",
                "code_all_loaded_after_loading",
                &[modules, Term::int(ITERATIONS)],
            )
            .expect("fixture runs");
        match result.view() {
            ReprView::Int(reductions) => reductions,
            other => panic!("reduction delta must be an integer: {other:?}"),
        }
    };

    let baseline = measure(&[]);
    let with_extra_modules = measure(&EXTRA_FIXTURES);

    // OTP 29 serves `code:all_loaded/0` in code_server, where
    // `code_server:all_loaded/1` runs a trapping `ets:select/2`. A pinned
    // +S1 probe over 1,000 calls measured 438,990 extra code_server reductions
    // after adding 500 modules. DREAM performs that registry walk in the
    // caller, so each additional module must contribute at least one charged
    // reduction per call here. Allow a small boundary tolerance for the two
    // `process_info/2` samples and recursive loop bookkeeping.
    let expected_slope = ITERATIONS * EXTRA_FIXTURES.len() as i64;
    assert!(
        with_extra_modules - baseline >= expected_slope - 5,
        "all_loaded must charge proportional registry work: baseline={baseline}, \
         crowded={with_extra_modules}, expected slope about {expected_slope}"
    );
}
