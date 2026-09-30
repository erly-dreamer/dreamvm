//! Real-BEAM coverage for OTP's combined heap/stack capacity boundary.
//!
//! DREAM stores Y registers separately from its young heap. That physical
//! choice must not make the stack free from the BEAM process's memory budget:
//! OTP's `GC_TEST` and `AH` macros reserve heap words, Y slots, the saved CP,
//! and one guard word from the same block.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

fn assert_killed(result: &erly_etf::Term) {
    let Term::Atom(atom) = &result else {
        panic!("probe must return killed or survived, got {result:?}");
    };
    assert_eq!(atom.as_str(), "killed");
}

#[test]
fn deep_y_stack_counts_toward_max_heap_size() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled_etf("heap_need_probe", "deep_stack_max_heap_kill", &[])
        .result
        .map(portable)
        .expect("selected fixture call must succeed");
    assert_killed(&result);
}

#[test]
fn ordinary_allocation_pressure_counts_the_open_stack_toward_max_heap_size() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled_etf("heap_need_probe", "ordinary_alloc_stack_max_heap_kill", &[])
        .result
        .map(portable)
        .expect("selected fixture call must succeed");
    assert_killed(&result);
}

#[test]
fn explicit_gc_counts_the_open_stack_toward_max_heap_size() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled_etf("heap_need_probe", "explicit_gc_stack_max_heap_kill", &[])
        .result
        .map(portable)
        .expect("selected fixture call must succeed");
    assert_killed(&result);
}

#[test]
fn existing_heap_reservation_probe_still_completes() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled_etf("heap_need_probe", "max_heap_kill", &[])
        .result
        .map(portable)
        .expect("selected fixture call must succeed");
    assert_killed(&result);
}
