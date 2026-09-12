//! Source guards for the scheduler-owned resident SelectVal terminal.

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
        .unwrap_or_else(|| panic!("missing resident SelectVal step: {needle}"))
}

fn assert_default_wake_scratch_is_cfg_isolated(run_loop: &str) {
    for body in [
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        std::mem::take(self.wakeups_scratch)
    }"#,
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        *self.wakeups_scratch = wakes;
    }"#,
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        std::mem::take(self.signal_wakeups_scratch)
    }"#,
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        *self.signal_wakeups_scratch = wakes;
    }"#,
    ] {
        assert!(
            run_loop.contains(body),
            "default wake scratch helper drifted"
        );
    }
    for body in [
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        Vec::new()
    }"#,
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw message wake"
        );
    }"#,
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        Vec::new()
    }"#,
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw signal wake"
        );
    }"#,
    ] {
        assert!(
            run_loop.contains(body),
            "selected wake helper must remain scratch-free"
        );
    }
    assert!(!run_loop.contains("slot.wakeups_scratch"));
    assert!(!run_loop.contains("slot.signal_wakeups_scratch"));
}

#[test]
fn select_val_qualifies_only_through_the_exact_execution_owner() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let prepare = rust_item(&interp, "fn prepare_select_val(");
    let opcode = rust_item(&interp, "fn op_select_val(");

    assert!(prepare.contains("holder.owner.same_dispatch_owner(&owner)"));
    assert!(prepare.contains("owner: ResidentActivatedOperandOwner::Execution"));
    assert!(prepare.contains("value: **value"));
    assert!(prepare.contains("owner: owner.shared()"));
    assert!(prepare.contains("Operand::Literal(value)"));
    assert!(prepare.contains("Register::X(index)"));
    assert!(prepare.contains("Register::Y(index)"));
    assert!(prepare.contains("unwrap_or(self.nil_word)"));
    assert!(opcode.contains("module: &ExecutionModuleDispatchBorrow"));
    assert!(!prepare.contains(".as_term()"));
    assert!(!prepare.contains("OffHeapTerm"));
    let (_, selected_and_default) = opcode
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected select_val arm remains explicit");
    let (selected, default) = selected_and_default
        .split_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("default select_val arm remains explicit");
    assert!(!selected.contains("peek_operand"));
    assert!(default.contains("peek_operand(src, self.process, module.activated_module())"));
}

#[test]
fn select_val_commit_keeps_complete_roots_through_install() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let install = rust_item(
        &kernel,
        "pub(crate) fn install_running_select_val_materialization(",
    );

    let target = position(install, "prepare_resident_select_val_target(&request)");
    let prepare = position(install, "prepare_same_vm_module_literal_batch_install(");
    let admit = position(install, "inventory.admit(admission)?");
    let commit = position(install, ".install()");
    let release = position(install, "drop(retained_zero_roots)");
    let partition = position(install, ".resident_select_val_result_partition(");
    let compare = position(install, ".complete_resident_select_val(");

    assert!(target < prepare);
    assert!(prepare < admit);
    assert!(admit < commit);
    assert!(commit < release);
    assert!(release < partition);
    assert!(partition < compare);
    assert!(install.contains("task.interp.abort_resident_select_val(request)"));
}

#[test]
fn select_val_comparison_is_lexical_ordered_and_dense_only_for_small() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let complete = rust_item(&interp, "pub fn complete_resident_select_val(");

    let small = position(complete, "with_term_ref(source, |value| value.as_small())");
    let index = position(
        complete,
        ".select_val_index_lookup(holder.resume_ip, value)",
    );
    let ordered = position(
        complete,
        "holder.values[1..].iter().zip(holder.labels.iter())",
    );
    let pair = position(complete, ".with_term_ref_pair(source, *case");
    let exact = position(complete, "select_val_exact_scalar_equal(&case)");

    assert!(small < index);
    assert!(index < ordered);
    assert!(ordered < pair);
    assert!(pair < exact);
}

#[test]
fn select_val_retries_inside_the_withdrawn_slot() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    assert_default_wake_scratch_is_cfg_isolated(&run_loop);
    let run_slot = rust_item(&run_loop, "fn run_one_slot(");
    let request = position(
        run_slot,
        "Err(InterpError::SelectValMaterializationRequested { request })",
    );
    let install = position(
        &run_slot[request..],
        ".install_running_select_val_materialization(",
    ) + request;
    let retry = position(
        &run_slot[install..],
        "RunningResidentMaterialization::Installed => continue",
    ) + install;
    let terminal = position(
        &run_slot[request..],
        "Err(InterpError::PutRecordMaterializationRequested { request })",
    ) + request;

    assert!(request < install);
    assert!(install < retry);
    let request_arm = &run_slot[request..terminal];
    assert!(request_arm.contains("slot.restore_default_message_wakes(iteration_wakeups)"));
    assert!(request_arm.contains("slot.restore_default_signal_wakes(iteration_signal_wakeups)"));
    assert_eq!(
        request_arm
            .matches("slot.take_default_message_wakes()")
            .count(),
        2
    );
    assert_eq!(
        request_arm
            .matches("slot.take_default_signal_wakes()")
            .count(),
        2
    );
    assert!(!request_arm.contains("RunResult::Waiting"));
    assert!(!request_arm.contains("ProcessStatus::"));
    assert!(run_slot.contains("InterpError::SelectValMaterializationFailed"));
}

#[test]
fn select_val_holder_is_in_running_roots_and_excluded_from_hibernate() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));

    assert!(interp.contains("InterpreterExecutionRootRole::ResidentSelectVal"));
    assert!(interp.contains("self.resident_select_val.is_none()"));
    assert!(interp.contains("hibernate root scope excludes select_val materialization"));
    assert!(inventory.contains("ResidentSelectVal => (MutableSlots, \"resident_select_val\")"));
}
