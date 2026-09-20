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
fn literal_move_retires_only_its_proven_overwrite_destination() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let prepare = rust_item(&interp, "fn prepare_operand(");

    let register_arm = position(prepare, "Operand::Register(reg @ Register::X(index))");
    let literal_arm = position(prepare, "Operand::Literal(value)");
    let reserve_destination = position(
        &prepare[literal_arm..],
        "let destination = self.reserve_operand_destination(destination)?",
    ) + literal_arm;
    let validate_plan =
        position(&prepare[literal_arm..], "let plan = match value.as_ref()") + literal_arm;
    let generation = position(
        &prepare[literal_arm..],
        "let generation = self\n                    .next_resident_operand_generation",
    ) + literal_arm;
    let reserve_holder = position(&prepare[literal_arm..], ".try_reserve_exact(1)") + literal_arm;
    let next_generation =
        position(&prepare[literal_arm..], "let next_generation = generation") + literal_arm;
    let build_holder = position(
        &prepare[literal_arm..],
        "let holder = ResidentOperandCohort",
    ) + literal_arm;
    let retire_destination = position(
        &prepare[literal_arm..],
        "*self.prepared_operand_destination_slot(destination) = self.nil_word",
    ) + literal_arm;
    let publish_generation = position(
        &prepare[literal_arm..],
        "self.next_resident_operand_generation = next_generation",
    ) + literal_arm;
    let publish_holder = position(
        &prepare[literal_arm..],
        "self.resident_operand = Some(holder)",
    ) + literal_arm;
    let emit_request = position(
        &prepare[literal_arm..],
        "Err(InterpError::OperandMaterializationRequested",
    ) + literal_arm;

    assert!(register_arm < literal_arm);
    assert!(!prepare[register_arm..literal_arm].contains("prepared_operand_destination_slot"));
    assert!(literal_arm < reserve_destination);
    assert!(reserve_destination < validate_plan);
    assert!(validate_plan < generation);
    assert!(generation < reserve_holder);
    assert!(reserve_holder < next_generation);
    assert!(next_generation < build_holder);
    assert!(build_holder < retire_destination);
    assert!(retire_destination < publish_generation);
    assert!(publish_generation < publish_holder);
    assert!(publish_holder < emit_request);
    assert!(
        !prepare[retire_destination..emit_request].contains('?'),
        "no fallible work may follow overwrite retirement before request publication"
    );
}

#[test]
fn materialization_retries_inside_the_withdrawn_slot() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    assert_default_wake_scratch_is_cfg_isolated(&run_loop);
    let run_slot = rust_item(&run_loop, "fn run_one_slot(");
    let request = position(
        run_slot,
        "Err(InterpError::OperandMaterializationRequested { request })",
    );
    let install = position(
        &run_slot[request..],
        ".install_running_operand_materialization(",
    ) + request;
    let retry = position(
        &run_slot[install..],
        "RunningResidentMaterialization::Installed => continue",
    ) + install;
    let terminal = position(
        run_slot,
        "Err(error @ InterpError::OperandMaterializationFailed(_))",
    );
    let arm_end = position(
        &run_slot[request..],
        "Err(InterpError::GetMapElementsSettlementRequested { request })",
    ) + request;

    assert!(request < install);
    assert!(install < retry);
    assert!(retry < terminal);
    let request_arm = &run_slot[request..arm_end];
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
