//! Structural guard for the direct module-activation reservation replay cut.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-code-server remains under the workspace crates directory")
        .to_path_buf()
}

fn read(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative)).expect("guarded Rust source")
}

fn bounded<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .and_then(|(_, suffix)| suffix.split_once(end))
        .map(|(body, _)| body)
        .expect("bounded source region")
}

fn rust_item<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("guarded Rust item");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded Rust item body");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("balanced guarded Rust item")
}

#[test]
fn all_mutation_producers_carry_the_lock_held_retry() {
    let root = workspace_root();
    let registry = read(&root, "crates/dreamvm-code-server/src/registry.rs");

    let failed = bounded(
        &registry,
        "pub enum PrepareFailedOnLoadPurgeError",
        "impl PartialEq for PrepareFailedOnLoadPurgeError",
    );
    assert!(failed.contains("ActivationReserved {"));
    assert!(failed.contains("retry: ModuleActivationRetry"));

    let nif = bounded(
        &registry,
        "pub enum ModuleNifLoadResult",
        "impl std::fmt::Debug for ModuleNifLoadResult",
    );
    assert!(nif.contains("ActivationReserved(ModuleActivationRetry)"));

    let load_binary_producer = bounded(
        &registry,
        "pub fn load_binary_stage_state(",
        "pub fn begin_module_nif_load(",
    );
    let nif_producer = bounded(
        &registry,
        "pub fn begin_module_nif_load(",
        "pub fn finalize_module_nif_load(",
    );
    let ordinary_producer = bounded(
        &registry,
        "pub fn prepare_old_callable_purge(",
        "pub fn prepare_failed_on_load_purge(",
    );
    let failed_producer = bounded(
        &registry,
        "pub fn prepare_failed_on_load_purge(",
        "fn reconcile_abandoned_hard_purge",
    );
    for producer in [
        load_binary_producer,
        nif_producer,
        ordinary_producer,
        failed_producer,
    ] {
        assert_eq!(producer.matches("probe_module_activation_retry").count(), 1);
        assert!(!producer.contains("module_activation_is_reserved"));
        assert!(!producer.contains(".module_activation_retry("));
        assert!(!producer.contains("a reserved activation has one retry control"));
        assert!(producer.contains("ActivationReserved"));
    }

    let probe = bounded(
        &registry,
        "fn probe_module_activation_retry(",
        "fn validate_prepared_activation(",
    );
    assert_eq!(probe.matches("self.modules.entry(name.clone())").count(), 1);
    assert_eq!(probe.matches("Arc::clone(&reservation.control)").count(), 1);
    assert_eq!(probe.matches("control.resolved.subscribe()").count(), 1);
    assert!(
        probe.find("Arc::clone(&reservation.control)").unwrap()
            < probe.find("control.resolved.subscribe()").unwrap()
    );
}

#[test]
fn interpreter_retains_one_operation_and_replays_only_direct_sites() {
    let root = workspace_root();
    let interp = read(&root, "crates/dreamvm-interp/src/lib.rs");
    let loading = read(
        &root,
        "crates/dreamvm-interp/src/dispatch/runtime_code_loading.rs",
    );
    let erts = read(
        &root,
        "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
    );
    let code_service = read(&root, "crates/dreamvm-sched/src/code_service.rs");

    assert_eq!(
        interp
            .matches("pending_module_activation_retry: Option<PendingModuleActivationRetry>")
            .count(),
        1,
        "the process owns exactly one activation-retry sidecar field"
    );
    assert!(interp.contains("enum ModuleActivationRetryOperation"));
    assert!(interp.contains("enum RuntimeBifResult"));
    let take_admission = rust_item(&interp, "pub fn take_callable_admission_future(");
    assert_eq!(
        take_admission
            .matches("let retry = state.retry.take()?;")
            .count(),
        1,
        "the exact retained retry is taken once"
    );
    let take_retry = take_admission
        .find("let retry = state.retry.take()?;")
        .expect("retained retry take");
    let restore_default_owner = take_admission
        .find(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if !state.direct && self.dispatch_module.is_none() {\n            let caller = self.ho_caller_modules.last()?;\n            self.dispatch_module = Some(caller.shared_execution_handle());\n        }",
        )
        .expect("default higher-order retry restores its absent dispatch owner");
    let selected_direct_only = take_admission
        .find(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n        debug_assert!(state.direct, \"selected callable admission is direct-only\");",
        )
        .expect("selected retry remains direct-only");
    assert!(take_retry < restore_default_owner);
    assert!(restore_default_owner < selected_direct_only);
    assert!(interp.contains("direct_module: site.is_direct().then_some(caller_module)"));
    assert!(interp.contains("self.process.fcalls = fcalls_before_instruction;"));
    assert!(interp.contains("resume_ip: self.process.ip"));
    assert!(loading.contains("ModuleNifLoadResult::ActivationReserved(retry)"));
    assert!(erts.contains("PrepareCallablePurge::ActivationReserved(retry)"));
    assert!(erts.contains("PrepareFailedOnLoadPurgeError::ActivationReserved"));

    let load_binary = bounded(
        &interp,
        "fn finish_pending_load_binary_purge(&mut self)",
        "fn settle_load_binary_purge(",
    );
    assert!(load_binary.contains("PurgeStart::ActivationReserved(_)"));
    assert!(!load_binary.contains("park_module_activation_retry"));
    assert_eq!(
        code_service
            .matches("LoadBinaryStageState::ActivationReserved(retry)")
            .count(),
        2,
        "both load-binary activation probes stay in the retained code operation"
    );
    assert!(code_service.contains("self.await_module_activation("));
}

#[test]
fn failed_on_load_absence_has_one_direct_false_mapping() {
    let root = workspace_root();
    let registry = read(&root, "crates/dreamvm-code-server/src/registry.rs");
    let erts = read(
        &root,
        "crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs",
    );
    let interp = read(&root, "crates/dreamvm-interp/src/lib.rs");

    let errors = bounded(
        &registry,
        "pub enum PrepareFailedOnLoadPurgeError",
        "impl PartialEq for PrepareFailedOnLoadPurgeError",
    );
    assert_eq!(errors.matches("NoModule {").count(), 1);
    assert_eq!(errors.matches("NoCandidate {").count(), 1);

    let prepare = bounded(
        &registry,
        "pub fn prepare_failed_on_load_purge(",
        "fn reconcile_abandoned_hard_purge",
    );
    let reconcile = prepare
        .find("self.reconcile_abandoned_hard_purge(name);")
        .expect("abandoned hard purge is reconciled first");
    let classify = prepare
        .find("if !self.is_registered(name) && !self.is_preloaded(name)")
        .expect("logical module absence has an exact classification");
    let entry = prepare
        .find("self.modules\n                .get(name)")
        .expect("registered-module candidate validation follows classification");
    assert!(reconcile < classify && classify < entry);

    let direct = bounded(
        &erts,
        "PurgeOp::PrepareOnLoad => match server.prepare_failed_on_load_purge(&module_name)",
        "PurgeOp::Complete =>",
    );
    let absent = direct
        .find("PrepareFailedOnLoadPurgeError::NoModule")
        .expect("direct prepare_on_load recognizes logical absence");
    let absent_false = direct[absent..]
        .find("false")
        .map(|offset| absent + offset)
        .expect("logical absence returns false");
    let activation = direct
        .find("PrepareFailedOnLoadPurgeError::ActivationReserved")
        .expect("activation reservation remains a retry");
    let other = direct
        .find("Err(_) =>")
        .expect("every other failed preparation remains badarg");
    assert!(absent < absent_false && absent_false < activation && activation < other);
    assert_eq!(direct.matches("Ok(atom(\"false\"))").count(), 0);

    let shared = bounded(
        &interp,
        "fn begin_purge_orchestration(",
        "fn install_callable_purge_scan(",
    );
    let absent = shared
        .find("PrepareFailedOnLoadPurgeError::NoModule")
        .expect("the shared coordinator handles a disappearing module");
    let failed = shared[absent..]
        .find("Some(PurgeStart::FailedTerminal)")
        .map(|offset| absent + offset)
        .expect("coordinator absence remains a failed terminal");
    assert!(absent < failed);
}

#[test]
fn scheduler_install_exit_and_root_laws_remain_explicit() {
    let root = workspace_root();
    let run_loop = read(&root, "crates/dreamvm-sched/src/run_loop/mod.rs");
    let drain = read(&root, "crates/dreamvm-sched/src/run_loop/drain.rs");
    let roots = read(&root, "crates/dreamvm-sched/src/root_inventory.rs");
    let interp = read(&root, "crates/dreamvm-interp/src/lib.rs");

    let install = bounded(
        &run_loop,
        "Err(InterpError::ModuleActivationPending { resume_ip })",
        "Err(InterpError::AwaitingMailbox",
    );
    assert!(install.contains("take_module_activation_retry_future"));
    assert!(install.contains("install_pending_trap"));
    assert!(install.contains("cancel_module_activation_retry"));
    assert!(install.contains("ModuleActivationRetryInstallFailed"));

    assert!(drain.contains("has_pending_module_activation_retry"));
    assert!(drain.contains("self.kernel.publish_pending_trap(pid);"));
    let wake = bounded(
        &drain,
        "fn resolve_ready_trap_completion(",
        "fn resolve_ready_trap(",
    );
    let cancel = wake
        .find("task.interp.cancel_module_activation_retry();")
        .expect("a nonreturned activation wake consumes its sidecar");
    let finish = wake
        .find("self.finish_consumed_trap_terminal(pid, terminal);")
        .expect("the generic catchable terminal is settled once");
    assert!(wake.contains("module_activation_wake_requires_cancel"));
    assert!(
        cancel < finish,
        "sidecar cancellation precedes catchable resume"
    );
    assert!(roots.contains("ModuleActivationRetry => (MutableSlots, \"module_activation_retry\")"));
    assert!(interp.contains("InterpreterExecutionRootRole::ModuleActivationRetry"));
    assert!(interp.contains("pending_module_activation_retry_root_count"));
    assert!(interp.contains("pending_module_activation_retry.is_none()"));
}
