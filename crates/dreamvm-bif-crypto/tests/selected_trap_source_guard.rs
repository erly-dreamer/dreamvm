//! Source guards for selected crypto worker and completion ownership.

#[test]
fn selected_crypto_recipes_replace_legacy_trap_builders() {
    let shared_trap = include_str!("../../dreamvm-resources/src/native_trap.rs");
    let rows = [
        (include_str!("../src/pbkdf2.rs"), 1_usize, 1_usize),
        (include_str!("../src/generate_key.rs"), 1, 1),
    ];
    for (source, resume_calls, legacy_calls) in rows {
        assert_eq!(
            source.matches("trap_blocking_resume_with(").count(),
            resume_calls
        );
        assert_eq!(source.matches("trap_blocking_with(").count(), legacy_calls);
        assert!(source.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    {\n        dreamvm_resources::native_trap::trap_blocking_with("
        ));
        assert!(source.contains(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n    {\n        dreamvm_resources::native_trap::trap_blocking_resume_with("
        ));
        for forbidden in ["OffHeapTerm", "ExecutionWord", "DetachedTerm"] {
            assert!(
                !source.contains(forbidden),
                "selected crypto worker source contains {forbidden}"
            );
        }
        assert!(source.contains("CancelToken"));
        assert!(source.contains("is_cancelled()"));
    }

    assert!(shared_trap.contains("guard: Option<CancelOnDrop>"));
    assert!(shared_trap.contains("let guard = CancelOnDrop::new(cancel.clone())"));
    assert!(shared_trap.contains("Poll::Ready(TrapCompletion::Resume(build(data)))"));

    let cacerts = include_str!("../src/cacerts.rs");
    assert_eq!(cacerts.matches("trap_blocking_resume_with(").count(), 2);
    assert_eq!(cacerts.matches("trap_blocking_with(").count(), 2);
    for forbidden in [
        "OffHeapTerm",
        "Arena::current",
        "copy_into",
        "ExecutionWord",
        "DetachedTerm",
    ] {
        assert!(
            !cacerts.contains(forbidden),
            "selected CA worker source contains {forbidden}"
        );
    }
    assert!(cacerts.contains("CancelToken"));
    assert!(cacerts.contains("is_cancelled()"));
    assert!(cacerts.contains("snapshot_or_lazy_fill"));
    assert!(cacerts.contains("explicit_replace"));

    let certificate = include_str!("../src/certificate_result.rs");
    for rejected in ["PlainTerm", "Answer", "TermLike", "OffHeapTerm"] {
        assert!(
            !certificate.contains(rejected),
            "certificate result must not contain generic or detached term carrier {rejected}"
        );
    }
}
