//! Compile-time boundaries for the private execution-word proof.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn execution_words_hide_raw_minting() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/execution_word/private_*.rs");
    tests.compile_fail("tests/ui/fragment_storage_word/*.rs");
    tests.compile_fail("tests/ui/structural_fragment/*.rs");
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn execution_words_are_inert_copy_send_sync_bits() {
    fn assert_inert_word<T: Copy + Send + Sync>() {}

    assert_inert_word::<dreamvm_term::ExecutionWord>();
    assert_inert_word::<dreamvm_term::FragmentStorageWord>();
    assert_inert_word::<dreamvm_term::ObjectStorageWord>();
    assert_inert_word::<dreamvm_term::SegmentId>();
    assert_inert_word::<dreamvm_term::WordCount>();
    assert_inert_word::<dreamvm_term::WordOffset>();

    fn assert_inert_proof<T: Send + Sync>() {}
    assert_inert_proof::<dreamvm_term::ValidatedFragmentStorageProof>();
}
