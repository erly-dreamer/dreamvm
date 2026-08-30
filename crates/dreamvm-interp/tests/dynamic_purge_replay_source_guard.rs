//! Source guard for dynamic `code:purge/1` activation retry.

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

fn ordered(haystack: &str, earlier: &str, later: &str) {
    let earlier = haystack
        .find(earlier)
        .unwrap_or_else(|| panic!("missing earlier source marker: {earlier}"));
    let later = haystack
        .find(later)
        .unwrap_or_else(|| panic!("missing later source marker: {later}"));
    assert!(
        earlier < later,
        "source marker must precede {later}: {earlier}"
    );
}

#[test]
fn dynamic_purge_replays_from_the_existing_register_inventory() {
    let interp = include_str!("../src/lib.rs");
    let pending = rust_item(interp, "struct PendingModuleActivationRetry {");
    assert!(pending.contains("original_x0: Option<ProcessWord>"));
    for forbidden in ["SmallVec", "dynamic_apply", "original_x1", "original_x2"] {
        assert!(
            !pending.contains(forbidden),
            "activation retry gained a second dynamic register carrier: {forbidden}"
        );
    }

    let rebase = rust_item(interp, "fn rebase_module_activation_retry_on_registers(");
    assert!(rebase.contains("pending.retry.is_some()"));
    assert!(rebase.contains("pending.original_x0 = None"));

    let purge = rust_item(interp, "fn try_purge_orchestrate(");
    assert!(!purge.contains("direct: bool"));
    assert!(!purge.contains("if !direct"));
    assert!(purge.contains("PurgeStart::ActivationReserved(retry)"));
    assert!(purge.contains("park_module_activation_retry(retry, operation, module_name)"));

    let apply3 = rust_item(interp, "fn try_intercept_apply3(");
    assert!(apply3.contains("Err(InterpError::ModuleActivationPending { .. })"));
    assert!(apply3.contains("rebase_module_activation_retry_on_registers"));
    for restore in [
        "self.process.x_regs[0] = apply_m",
        "self.process.x_regs[1] = apply_f",
        "self.process.x_regs[2] = apply_a",
    ] {
        assert!(apply3.contains(restore));
    }
    ordered(
        apply3,
        "self.process.rebase_module_activation_retry_on_registers()",
        "self.process.x_regs[0] = apply_m",
    );
    ordered(apply3, "self.process.x_regs[2] = apply_a", "Some(step)");

    let apply2 = rust_item(interp, "fn try_intercept_apply2(");
    assert!(apply2.contains("Err(InterpError::ModuleActivationPending { .. })"));
    assert!(apply2.contains("rebase_module_activation_retry_on_registers"));
    assert!(apply2.contains("self.restore_dynamic_apply_args(saved)"));
    ordered(
        apply2,
        "self.process.rebase_module_activation_retry_on_registers()",
        "self.restore_dynamic_apply_args(saved)",
    );
    ordered(
        apply2,
        "self.restore_dynamic_apply_args(saved)",
        "return Some(step)",
    );

    let roots = rust_item(interp, "pub fn visit_execution_roots_mut");
    assert!(roots.contains("pending.original_x0.as_mut()"));
    assert!(roots.contains("InterpreterExecutionRootRole::ModuleActivationRetry"));
}

#[test]
fn real_stale_fun_probe_pins_the_dynamic_purge_and_undef_frame() {
    let differential =
        include_str!("../../dreamvm-cli/tests/dream_fun_generation_lifecycle_diff.rs");
    let probe = rust_item(
        differential,
        "fn apply2_local_fun_generation_and_undef_frame_match_pinned_otp()",
    );
    assert!(probe.contains("false = code:purge(convergence_fun_gen)"));
    assert!(probe.contains("try F()"));
    assert!(probe.contains("class_reason|error:undef"));
    assert!(probe.contains("top_frame_size|3"));
    assert!(probe.contains("top_names_a_fun|true"));
    assert!(probe.contains("top_args|[]"));
    assert!(probe.contains("top_location|[]"));
    assert!(probe.contains("let otp = eval_otp(&otp_root"));
    assert!(probe.contains("let dream = eval_dream(&otp_root"));
}
