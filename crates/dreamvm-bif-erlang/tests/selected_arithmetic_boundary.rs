//! Selected lexical arithmetic semantics and terminal-failure evidence.

#![cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]

#[test]
fn selected_add_subtract_multiply_preserve_exact_semantics_and_failure_classes() {
    dreamvm_bif_erlang::test_selected_arithmetic_boundary();
}
