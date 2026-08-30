//! Source guard for selected `erlang:hibernate/0` term authority.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_hibernate_zero_uses_the_exact_process_term_context() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let prepare = rust_item(interp, "pub fn prepare_hibernate0_result(");
    let verify = rust_item(
        interp,
        "pub fn assert_hibernate_handoff_with_current_terms(",
    );
    let dispatch = rust_item(interp, "fn try_intercept_hibernate(");

    assert!(prepare.contains("ProcessTermContext<'_>"));
    assert!(prepare.contains(".atom_word(ok)"));
    assert!(!prepare.contains("ResidentOps"));
    assert!(!prepare.contains("TermBuilder"));
    assert!(!prepare.contains("OffHeapTerm"));

    assert!(verify.contains(".with_term_ref(self.x_regs[0]"));
    assert!(verify.contains(".as_atom()"));
    assert!(verify.contains("Some(ok.atom())"));
    assert!(!verify.contains("exact_current_atom_registry_index"));

    assert!(dispatch.contains(".term_context"));
    assert!(dispatch.contains("do_hibernate0(self.process, terms, &ok, resume_ip)"));
    assert!(!dispatch.contains("context.resident_ops"));
}

#[test]
fn selected_hibernate_zero_preserves_the_scheduler_handoff_order() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected_marker =
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn do_hibernate0<P: SchedulingPolicy>(";
    let prepare = rust_item(interp, selected_marker);

    let quiescent = prepare
        .find("assert_hibernate_entry_quiescent")
        .expect("hibernate entry is checked");
    let result = prepare
        .find("prepare_hibernate0_result")
        .expect("hibernate result is installed");
    let continuation = prepare
        .find("HibernateContinuation::ResumeCaller")
        .expect("caller continuation is retained");
    let handoff = prepare
        .find("assert_hibernate_handoff_with_current_terms")
        .expect("resident handoff is checked");
    assert!(quiescent < result);
    assert!(result < continuation);
    assert!(continuation < handoff);
}
