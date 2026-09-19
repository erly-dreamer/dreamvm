//! Source guard for dynamic `code:purge/1` activation retry.

#[path = "support/rust_source.rs"]
mod rust_source;

use rust_source::{has_immediate_prefix, item as rust_item, items as rust_items};

fn ordered(haystack: &str, earlier: &str, later: &str) {
    rust_source::ordered(haystack, &[earlier, later]);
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
    let callable_rebase = rust_item(interp, "fn rebase_direct_callable_admission_retry_x0(");
    assert!(callable_rebase.contains("pending.direct"));
    assert!(callable_rebase.contains("pending.retry.is_some()"));
    assert!(callable_rebase.contains("pending_callable_admission_root = Some(replay_x0)"));

    let classifier = rust_item(interp, "fn selected_dynamic_mfa_requires_register_restore(");
    for replay_safe in [
        "runtime_dispatch_requires_register_restore(step)",
        "InterpError::ModuleActivationPending { .. }",
        "InterpError::StatelessBifDispatchRequested { .. }",
        "InterpError::CallablePurgePending { .. }",
        "InterpError::SelectedCallTraceEmissionRequested { .. }",
        "InterpError::SelectedTraceSemanticService { .. }",
        "InterpError::RuntimeDebuggerSendRequested { .. }",
    ] {
        assert!(
            classifier.contains(replay_safe),
            "dynamic-MFA replay classifier lost {replay_safe}"
        );
    }
    for not_replay_safe in [
        "SelectedTracePatternSourceRequested",
        "PersistentTermSettlementRequested",
        "EtsSettlementRequested",
        "LexicalSemanticWorkspaceRequested",
        "LexicalSemanticRootRequested",
        "LexicalSemanticService",
        "ResidentExceptionMaterializationRequested",
    ] {
        assert!(
            !classifier.contains(not_replay_safe),
            "dynamic-MFA replay cannot restore over {not_replay_safe}"
        );
    }

    let purge = rust_item(interp, "fn try_purge_orchestrate(");
    assert!(!purge.contains("direct: bool"));
    assert!(!purge.contains("if !direct"));
    assert!(purge.contains("PurgeStart::ActivationReserved(retry)"));
    assert!(purge.contains("park_module_activation_retry(retry, operation, module_name)"));

    let apply3 = rust_item(interp, "fn try_intercept_apply3(");
    assert!(apply3.contains("Err(InterpError::ModuleActivationPending { .. })"));
    assert!(apply3.contains("Err(InterpError::CallablePurgePending { .. })"));
    assert!(apply3.contains("selected_dynamic_mfa_requires_register_restore(&step)"));
    assert!(apply3.contains("rebase_module_activation_retry_on_registers"));
    assert!(apply3.contains("rebase_direct_callable_admission_retry_x0(apply_m)"));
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
    ordered(
        apply3,
        ".rebase_direct_callable_admission_retry_x0(apply_m)",
        "self.process.x_regs[0] = apply_m",
    );
    ordered(apply3, "self.process.x_regs[2] = apply_a", "Some(step)");

    assert!(interp.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn try_intercept_apply2("
    ));
    assert!(interp.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn try_intercept_apply2("
    ));
    let apply2_items = rust_items(interp, "fn try_intercept_apply2(");
    assert_eq!(apply2_items.len(), 2, "one apply/2 item exists per cfg");
    let selected_apply2 = apply2_items
        .iter()
        .copied()
        .find(|item| {
            rust_source::code(item).contains("let apply_fun = *self.process.x_regs.first()?;")
        })
        .expect("selected apply/2 item");
    let default_apply2 = apply2_items
        .iter()
        .copied()
        .find(|item| {
            rust_source::code(item).contains("let saved = self.install_dynamic_apply_args(&args);")
        })
        .expect("default apply/2 item");
    assert!(has_immediate_prefix(
        interp,
        selected_apply2,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    "
    ));
    assert!(has_immediate_prefix(
        interp,
        default_apply2,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    "
    ));

    for retained in [
        "let apply_fun = *self.process.x_regs.first()?;",
        "let apply_arguments = *self.process.x_regs.get(1)?;",
        "Err(InterpError::ModuleActivationPending { .. })",
        "Err(InterpError::CallablePurgePending { .. })",
        "selected_dynamic_mfa_requires_register_restore(&step)",
        "self.process.rebase_module_activation_retry_on_registers();",
        ".rebase_direct_callable_admission_retry_x0(apply_fun);",
        "self.process.x_regs[0] = apply_fun;",
        "self.process.x_regs[1] = apply_arguments;",
    ] {
        assert!(
            selected_apply2.contains(retained),
            "selected apply/2 retry lost {retained}"
        );
    }
    assert!(!selected_apply2.contains("install_dynamic_apply_args"));
    assert!(!selected_apply2.contains("restore_dynamic_apply_args"));
    ordered(
        selected_apply2,
        "self.process.rebase_module_activation_retry_on_registers();",
        "self.process.x_regs[0] = apply_fun;",
    );
    ordered(
        selected_apply2,
        ".rebase_direct_callable_admission_retry_x0(apply_fun);",
        "self.process.x_regs[0] = apply_fun;",
    );
    ordered(
        selected_apply2,
        "self.process.x_regs[0] = apply_fun;",
        "self.process.x_regs[1] = apply_arguments;",
    );
    ordered(
        selected_apply2,
        "self.process.x_regs[1] = apply_arguments;",
        "Some(step)",
    );

    assert!(default_apply2.contains("Err(InterpError::ModuleActivationPending { .. })"));
    assert!(default_apply2.contains("rebase_module_activation_retry_on_registers"));
    assert!(default_apply2.contains("self.restore_dynamic_apply_args(saved)"));
    ordered(
        default_apply2,
        "self.process.rebase_module_activation_retry_on_registers()",
        "self.restore_dynamic_apply_args(saved)",
    );
    ordered(
        default_apply2,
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
