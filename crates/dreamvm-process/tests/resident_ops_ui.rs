//! Compile-time boundaries for call-scoped resident authority.

#[test]
fn resident_ops_cannot_escape_or_recover_raw_storage() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/resident_ops/callback_scope_cannot_escape.rs");
    tests.compile_fail("tests/ui/resident_ops/no_deref.rs");

    tests.compile_fail("tests/ui/resident_ops/no_raw_accessors_selected.rs");
}

#[test]
fn resident_ops_remains_thread_bound() {
    trait AmbiguousIfSend<A> {
        fn marker() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    struct IfSend;
    impl<T: ?Sized + Send> AmbiguousIfSend<IfSend> for T {}

    trait AmbiguousIfSync<A> {
        fn marker() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    struct IfSync;
    impl<T: ?Sized + Sync> AmbiguousIfSync<IfSync> for T {}

    let _ = <dreamvm_process::ResidentOps<'static, 'static> as AmbiguousIfSend<_>>::marker;
    let _ = <dreamvm_process::ResidentOps<'static, 'static> as AmbiguousIfSync<_>>::marker;
}

#[test]
fn resident_generation_requires_unique_published_custody() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/resident_ops/generation_claim_cannot_clone.rs");
    tests.compile_fail("tests/ui/resident_ops/generation_claim_cannot_be_forged.rs");
    tests.compile_fail("tests/ui/resident_ops/directory_close_requires_generation_claim.rs");
    tests.compile_fail("tests/ui/resident_ops/runtime_publication_requires_claim_transfer.rs");
}
