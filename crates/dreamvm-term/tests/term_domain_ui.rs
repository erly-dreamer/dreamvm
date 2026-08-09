//! Compile-time ownership boundaries for VM term publication.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn term_publication_authority_is_borrowed_and_thread_bound() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/term_domain/*.rs");
}
