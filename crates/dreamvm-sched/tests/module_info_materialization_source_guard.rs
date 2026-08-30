//! Source guards for the selected resident `module_info/1,2` transaction.

#[test]
fn module_info_uses_one_fused_commit_and_immediate_replay() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");

    assert!(interp.contains("ModuleInfoMaterializationRequested"));
    assert!(interp.contains("prepare_module_info_term_build"));
    assert!(interp.contains("InterpreterExecutionRootRole::ResidentModuleInfo"));
    assert!(kernel.contains("prepare_same_vm_module_literal_term_build"));
    assert!(kernel.contains("install_running_module_info_materialization"));
    assert!(run_loop.contains("Err(InterpError::ModuleInfoMaterializationRequested { request })"));
    assert!(run_loop.contains("Ok(()) => continue"));
}

#[test]
fn module_info_plan_pins_otp_order_and_complete_key_set() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let helper = include_str!("../../dreamvm-interp/src/dispatch/runtime_module_info.rs");

    for key in [
        "module",
        "md5",
        "exports",
        "functions",
        "nifs",
        "attributes",
        "compile",
        "native_addresses",
        "native",
    ] {
        assert!(
            interp.contains(&format!("\"{key}\" => ModuleInfoKey")),
            "selected dispatcher must recognize {key}"
        );
    }
    let module = interp.find("module_info_atom(\"module\")").unwrap();
    let exports = interp[module..]
        .find("module_info_atom(\"exports\")")
        .map(|offset| module + offset)
        .unwrap();
    let attributes = interp[exports..]
        .find("module_info_atom(\"attributes\")")
        .map(|offset| exports + offset)
        .unwrap();
    let compile = interp[attributes..]
        .find("module_info_atom(\"compile\")")
        .map(|offset| attributes + offset)
        .unwrap();
    let md5 = interp[compile..]
        .find("module_info_atom(\"md5\")")
        .map(|offset| compile + offset)
        .unwrap();
    assert!(module < exports && exports < attributes && attributes < compile && compile < md5);
    assert!(!helper.contains(".as_term()"));
}

#[test]
fn selected_module_info_admits_atoms_through_the_exact_process_term_context() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let start = interp
        .find("fn try_intercept_selected_module_info(")
        .expect("selected module-info dispatcher");
    let end = interp[start..]
        .find("\n    fn install_dynamic_apply_args(")
        .map(|offset| start + offset)
        .expect("end of selected module-info dispatcher");
    let dispatcher = &interp[start..end];

    assert!(dispatcher.contains("let Some(terms) = ctx.term_context"));
    assert_eq!(
        dispatcher.matches("with_selected_resident_term(").count(),
        2
    );
    assert_eq!(dispatcher.matches("value.as_atom()").count(), 2);
    assert!(dispatcher.contains("ctx.atom_table.by_name(module_atom.as_str())"));
    assert!(dispatcher.contains("match key_atom.as_str()"));
    assert!(!dispatcher.contains("resident_ops"));
    assert!(!dispatcher.contains("exact_current_atom_registry_index"));
    assert!(!dispatcher.contains("by_raw_index"));
    assert!(!dispatcher.contains("Atom::from_utf8"));

    assert!(dispatcher.contains(".module_table"));
    assert!(dispatcher.contains("acquire_current_for_dispatch(&module_atom)"));
    assert!(dispatcher.contains("ExecutionModuleOwner::activated(activated).dispatch_borrow()"));
    assert!(dispatcher.contains("self.process.prepare_module_info("));
}

#[test]
fn every_retrying_route_restores_pre_call_state() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    assert!(interp.contains("runtime_dispatch_requires_register_restore(&step)"));
    assert!(
        interp
            .matches("runtime_dispatch_requires_register_restore(&step)")
            .count()
            >= 3
    );
    assert!(interp.contains("self.process.fcalls = fcalls_before_instruction"));
    assert!(interp.contains("pending.execution = ApplyFunExecution::NativePending { bif, arity }"));
    assert!(interp.contains("is_ready_module_info_replay"));
    assert!(interp.contains("if !ready_module_info_replay"));
    assert!(interp.contains("if !ready_replay"));
}

#[test]
fn module_info_nifs_uses_the_retained_activated_generation_snapshot() {
    let activated = include_str!("../../dreamvm-code-server/src/activated_module.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    assert!(activated.contains("nifs: Box<[ActivatedNifDescriptor]>"));
    assert!(activated.contains("pub fn nif_descriptors"));
    assert!(interp.contains("owner.activated_module().nif_descriptors()"));
    assert!(interp.contains("ModuleInfoKey::Nifs => build_module_info_mfa_list"));
    assert!(interp.contains("ModuleInfoKey::NativeAddresses => builder.nil()"));
}

#[test]
fn module_info_failures_remain_typed_before_publication() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");

    assert!(kernel.contains("install_running_resident_transaction_failure"));
    assert!(kernel.contains("ResidentExceptionInstallMetadata::resume_system_limit()"));
    assert!(kernel.contains("ResidentExceptionInstallMetadata::resume_emergency_nil()"));
    assert!(run_loop.contains("PendingResidentMaterialization::ModuleInfo(request)"));
    assert!(run_loop.contains("install_running_module_info_materialization"));
    assert!(run_loop.contains("InterpError::ModuleInfoMaterializationFailed(failure)"));
    assert!(interp.contains("InterpError::ModuleInfoMaterializationFailed(_)"));
}
