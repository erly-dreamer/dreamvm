//! Real-BEAM coverage for OTP's combined heap/stack capacity boundary.
//!
//! DREAM stores Y registers separately from its young heap. That physical
//! choice must not make the stack free from the BEAM process's memory budget:
//! OTP's `GC_TEST` and `AH` macros reserve heap words, Y slots, the saved CP,
//! and one guard word from the same block.

use dreamvm_term::ReprView;
use dreamvm_test_harness::Harness;

fn assert_killed(result: &dreamvm_term::Term) {
    let ReprView::Atom(atom) = result.view() else {
        panic!("probe must return killed or survived, got {result:?}");
    };
    assert_eq!(atom.atom().as_str(), "killed");
}

#[test]
fn deep_y_stack_counts_toward_max_heap_size() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled("heap_need_probe", "deep_stack_max_heap_kill", &[])
        .expect_ok();
    assert_killed(&result);
}

#[test]
fn ordinary_allocation_pressure_counts_the_open_stack_toward_max_heap_size() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled("heap_need_probe", "ordinary_alloc_stack_max_heap_kill", &[])
        .expect_ok();
    assert_killed(&result);
}

#[test]
fn explicit_gc_counts_the_open_stack_toward_max_heap_size() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled("heap_need_probe", "explicit_gc_stack_max_heap_kill", &[])
        .expect_ok();
    assert_killed(&result);
}

#[test]
fn existing_heap_reservation_probe_still_completes() {
    let mut harness = Harness::new();
    harness
        .load_fixture("heap_need_probe")
        .expect("heap_need_probe fixture must load");

    let result = harness
        .run_scheduled("heap_need_probe", "max_heap_kill", &[])
        .expect_ok();
    assert_killed(&result);
}
