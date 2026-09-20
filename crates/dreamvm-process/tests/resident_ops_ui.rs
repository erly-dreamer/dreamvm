//! Compile-time boundaries for call-scoped resident authority.

#[test]
fn resident_ops_cannot_escape_or_recover_raw_storage() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/resident_ops/callback_scope_cannot_escape.rs");
    tests.compile_fail("tests/ui/resident_ops/no_deref.rs");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    tests.compile_fail("tests/ui/resident_ops/no_raw_accessors.rs");
    #[cfg(feature = "term-heap-kernel-migration")]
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

    let _ = <dreamvm_process::ResidentOps<'static> as AmbiguousIfSend<_>>::marker;
    let _ = <dreamvm_process::ResidentOps<'static> as AmbiguousIfSync<_>>::marker;
}
