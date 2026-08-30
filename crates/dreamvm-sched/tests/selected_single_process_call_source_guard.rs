//! Source guard for retiring raw-Term single-process calls from selected builds.

fn assert_selected_cfg_closed(source: &str, function: &str) {
    let needle = format!("fn {function}");
    let start = source.find(&needle).unwrap_or_else(|| panic!("{function}"));
    let prefix = &source[start.saturating_sub(192)..start];
    assert!(
        prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "{function} must remain absent from selected interpreter builds",
    );
}

#[test]
fn raw_term_call_helpers_are_default_only() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    for function in [
        "set_args(",
        "call_function(",
        "call_function_with_policy<",
        "call_function_shared(",
        "call_function_shared_with_bif_table(",
        "call_function_shared_with_epoch(",
        "call_function_shared_with_epoch_and_bif_table(",
        "call_function_with_modules<",
        "seed_call_owners<",
        "call_function_inner<",
    ] {
        assert_selected_cfg_closed(interp, function);
    }
}

#[test]
fn facade_calls_use_exact_scheduler_activation() {
    let facade = include_str!("../../dreamvm/src/lib.rs");
    let start = facade.find("fn execute_entry(").expect("facade call entry");
    let end = facade[start..]
        .find("\n    /// Build a scheduler seeded")
        .map(|offset| start + offset)
        .expect("end of facade call entry");
    let entry = &facade[start..end];

    assert!(entry.contains("try_build_persistent_scheduler()"));
    assert!(entry.contains("let activated = dispatch"));
    assert!(entry.contains(".get(&module_idx)"));
    assert!(entry.contains("try_spawn_activated_module("));
    assert!(!entry.contains("call_function"));
}

#[test]
fn default_cross_module_evidence_drives_committed_beam() {
    let oracle = include_str!("../../dreamvm-interp/tests/call_cross_module_closure.rs");

    assert!(oracle.contains("load_fixture(\"foldl_closure_env_test\")"));
    assert!(oracle.contains("h.call("));
    assert!(oracle.contains("OTP returns `{6, [c, b, a]}`"));
}
