//! Source guard for selected `maps:iterator/2` fun-order admission.

#[test]
fn selected_maps_iterator_fun_order_uses_exact_callable_projection() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let start = interp
        .find("fn is_maps_iterator_fun_order(")
        .expect("maps iterator fun-order classifier");
    let end = interp[start..]
        .find("\n    fn unicode_bif_defers_to_bytecode(")
        .map(|offset| start + offset)
        .expect("end of maps iterator fun-order classifier");
    let classifier = &interp[start..end];

    assert!(classifier.contains("ctx.term_context"));
    assert!(classifier.contains("with_selected_resident_term("));
    assert!(classifier.contains("self.process.x_regs[1]"));
    assert!(classifier.contains("order.callable_arity()"));
    assert!(classifier.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
    assert_eq!(classifier.matches(".view()").count(), 1);
}

#[test]
fn maps_iterator_fun_order_evidence_uses_committed_beam_and_pinned_otp() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("selected_maps_iterator_fun_order_oracle.rs");

    assert!(fixtures.contains("MAPS_ITERATOR_FUN_BEAM"));
    assert!(oracle.contains("fixture_bytes(FIXTURE)"));
    assert!(oracle.contains("spawn_activated_module"));
    assert!(oracle.contains("OtpInstallation::discover"));
    assert!(oracle.contains("[3,2,1]\\n[1,2,3]\\n"));
}
