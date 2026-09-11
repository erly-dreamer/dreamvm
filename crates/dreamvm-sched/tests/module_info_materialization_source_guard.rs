//! Source guards for the selected resident `module_info/1,2` transaction.

fn section<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    source
        .split_once(start)
        .and_then(|(_, tail)| tail.split_once(end))
        .map(|(body, _)| body)
        .unwrap_or_else(|| panic!("missing bounded source section: {start} .. {end}"))
}

#[test]
fn module_info_uses_one_fused_commit_and_immediate_replay() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");

    let request = section(
        interp,
        "impl ModuleInfoMaterializationRequest {",
        "struct ResidentModuleInfoCohort",
    );
    assert!(request.contains("prepare_module_info_term_build_plan("));

    let transaction = section(
        kernel,
        "pub(crate) fn install_running_module_info_materialization(",
        "fn import_running_selected_introspect_source(",
    );
    let plan = transaction
        .find("let plan = request.prepare_plan()?")
        .expect("the complete module-info plan is prepared first");
    let prepare = transaction
        .find("prepare_same_vm_module_literal_term_build(")
        .expect("literal import and answer construction share one preparation");
    let install = transaction
        .find("let commit = prepared")
        .expect("the fused build has one install terminal");
    let publish = transaction
        .find("resident_module_info_result_partition(prepared_target)")
        .expect("the installed result publishes once");
    assert!(plan < prepare && prepare < install && install < publish);
    assert!(transaction.contains("RunningResidentMaterialization::Retry(request)"));
    assert!(transaction.contains("abort_resident_module_info(request)"));

    let replay = section(
        run_loop,
        "Err(InterpError::ModuleInfoMaterializationRequested { request }) => {",
        "Err(InterpError::SelectedTracePatternSourceRequested { request }) => {",
    );
    assert!(replay.contains("install_running_module_info_materialization("));
    assert!(replay.contains("RunningResidentMaterialization::Installed => continue"));
    assert!(replay.contains("PendingResidentMaterialization::ModuleInfo(request)"));
    assert!(replay.contains("InterpError::ModuleInfoMaterializationFailed(failure)"));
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
