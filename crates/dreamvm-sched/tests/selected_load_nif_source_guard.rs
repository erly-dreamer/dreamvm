//! Structural guard for selected Rustler module-init ownership.

#![cfg(feature = "term-heap-kernel-migration")]

fn source(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"))
}

#[test]
fn nif_init_send_retains_one_rollback_authority() {
    let task = source(concat!(env!("CARGO_MANIFEST_DIR"), "/src/task.rs"));
    assert!(task.contains("PendingResidentSendCompletion::NifInit {"));
    assert!(task.contains("request: Some(request)"));
    assert!(task.contains("code_server,"));
    assert!(task.contains("pub(crate) fn take_nif_init("));
}

#[test]
fn every_native_send_fatal_stage_uses_the_consuming_abort_funnel() {
    let kernel = source(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/process_kernel.rs"
    ));
    assert!(kernel.contains("fn abort_pending_nif_init_send("));
    assert!(kernel.contains("fn rollback_nif_init_send_completion("));
    assert!(kernel.contains("task.interp.abort_resident_nif_init(&request)"));
    assert!(kernel.contains("server.finalize_module_nif_load(attempt, None)"));

    let start = kernel
        .find("pub(crate) fn settle_running_selected_send(")
        .expect("selected send settlement exists");
    let end = kernel[start..]
        .find("fn settle_rust_host_selected_send_in(")
        .map(|offset| start + offset)
        .expect("task-independent send follows the running settlement");
    let settlement = &kernel[start..end];
    for marker in [
        "PendingResidentSend::NativeUnprepared",
        "PendingResidentSend::SourcesPrepared",
        "PendingResidentSend::NativePreparing",
        "PendingResidentSend::Prepared",
    ] {
        let stage = settlement
            .find(marker)
            .unwrap_or_else(|| panic!("missing selected NIF-init send stage {marker}"));
        assert!(
            settlement[stage..].contains("abort_selected_send_completion("),
            "{marker} must retain the consuming abort funnel",
        );
    }
}

#[test]
fn selected_init_uses_no_legacy_term_send_source() {
    let kernel = source(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/process_kernel.rs"
    ));
    let start = kernel
        .find("struct ResidentNifInitProcessEnv")
        .expect("selected NIF-init environment exists");
    let end = kernel[start..]
        .find("impl<'scope> ActiveBeamKernelScope")
        .map(|offset| start + offset)
        .unwrap_or(kernel.len());
    let init = &kernel[start..end];
    assert!(!init.contains("Term::raw"));
    assert!(!init.contains("OffHeapTerm"));
}
