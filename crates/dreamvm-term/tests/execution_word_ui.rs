//! Compile-time boundaries for the private execution-word proof.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn execution_words_hide_raw_minting_and_stay_on_the_owner_thread() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/execution_word/*.rs");
}
