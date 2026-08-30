//! Source guards for the scheduler-owned resident operand terminal.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched must remain under <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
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

fn position(source: &str, needle: &str) -> usize {
    source
        .find(needle)
        .unwrap_or_else(|| panic!("missing resident operand terminal step: {needle}"))
}

#[test]
fn operand_commit_retains_every_owner_until_infallible_publication() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let install = rust_item(
        &kernel,
        "pub(crate) fn install_running_operand_materialization(",
    );

    let prepare_target = position(install, "prepare_resident_operand_target(&request)");
    let prepare_heap = position(install, "prepare_same_vm_module_literal_batch_install(");
    let admit = position(install, "inventory.admit(admission)?");
    let commit = position(install, ".install()");
    let release_zeros = position(install, "drop(retained_zero_roots)");
    let release_request = position(install, "drop(request)");
    let partition = position(
        install,
        ".resident_operand_result_partition(prepared_target)",
    );
    let publish = position(install, ".publish(built)");

    assert!(prepare_target < prepare_heap);
    assert!(prepare_heap < admit);
    assert!(admit < commit);
    assert!(commit < release_zeros);
    assert!(release_zeros < release_request);
    assert!(release_request < partition);
    assert!(partition < publish);
    assert!(install.contains("task.interp.abort_resident_operand(request)"));
}

#[test]
fn materialization_retries_inside_the_withdrawn_slot() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let run_slot = rust_item(&run_loop, "fn run_one_slot(");
    let request = position(
        run_slot,
        "Err(InterpError::OperandMaterializationRequested { request })",
    );
    let install = position(
        &run_slot[request..],
        ".install_running_operand_materialization(",
    ) + request;
    let retry = position(&run_slot[install..], "Ok(()) => continue") + install;
    let terminal = position(
        run_slot,
        "Err(error @ InterpError::OperandMaterializationFailed(_))",
    );

    assert!(request < install);
    assert!(install < retry);
    assert!(retry < terminal);
    let request_arm = &run_slot[request..retry];
    assert!(request_arm.contains("slot.wakeups_scratch"));
    assert!(request_arm.contains("slot.signal_wakeups_scratch"));
    assert!(request_arm.contains("slot.deleted_modules_scratch"));
    assert!(!request_arm.contains("slot.loaded_modules_scratch"));
    assert!(!request_arm.contains("RunResult::Waiting"));
    assert!(!request_arm.contains("ProcessStatus::"));
}

#[test]
fn interpreter_replay_and_hibernate_guards_remain_closed() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let requested = position(
        &interp,
        "e @ InterpError::OperandMaterializationRequested { .. }",
    );
    let next_boundary = position(
        &interp[requested..],
        "Err(DispatchStop::Error(e @ InterpError::ModuleActivationPending",
    ) + requested;
    let replay = &interp[requested..next_boundary];
    assert!(replay.contains("self.process.fcalls = fcalls_before_instruction"));
    assert!(replay.contains("self.save_dispatch_module()"));
    assert!(interp.contains("self.resident_operand.is_none()"));
    assert!(interp.contains("hibernate root scope excludes operand materialization"));
}
