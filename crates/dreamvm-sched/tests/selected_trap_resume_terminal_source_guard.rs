//! Source guards for the selected parked-trap destination terminal.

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
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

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

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing trap terminal step: {marker}"))
}

#[test]
fn one_resume_context_reaches_every_exact_parked_destination() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let destination = rust_item(
        &drain,
        "impl ResumeDestination for ParkedTrapResumeDestination<'_>",
    );
    for required in [
        "install_parked_trap_detached_return",
        "install_parked_trap_return",
        "install_parked_prim_file_list_dir_return",
        "install_parked_trap_owned_return",
        "install_parked_trap_owned_return_build",
        "install_parked_trap_fresh_exception",
        "install_parked_trap_owned_fresh_exception",
        "install_parked_trap_exception",
    ] {
        assert!(
            destination.contains(required),
            "missing exact destination terminal: {required}"
        );
    }
    let resolve = rust_item(&drain, "fn resolve_ready_trap_completion(");
    assert_eq!(resolve.matches("ResumeContext::new").count(), 1);
    assert_eq!(resolve.matches("recipe.resume(").count(), 1);
    assert_eq!(resolve.matches("context.into_terminal()").count(), 1);
    assert_eq!(resolve.matches("finish_consumed_trap_terminal").count(), 1);
    assert!(resolve.contains("std::panic::catch_unwind"));
    assert!(resolve.contains("ResumeContextTerminal::Returned"));
    assert!(resolve.contains("ResumeContextTerminal::Raised"));
    assert!(resolve.contains("ResumeContextTerminal::Failed"));
    assert!(resolve.contains("ResumeContextTerminal::Unattempted"));
}

#[test]
fn list_dir_warning_and_return_share_one_retryable_prepublication_terminal() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let error = read(root.join("crates/dreamvm-error/src/lib.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let resident_store = read(root.join("crates/dreamvm-sched/src/resident_store.rs"));
    let warning = rust_item(&error, "pub struct FilenameWarning {");
    assert!(warning.contains("caller: dreamvm_term::Pid"));
    assert!(warning.contains("raw_name: Box<[u8]>"));
    assert!(!warning.contains("group_leader"));
    assert!(!warning.contains("time_us"));
    let request = rust_item(&error, "pub struct PrimFileListDirResumeRequest {");
    assert!(request.contains("warnings: Vec<FilenameWarning>"));
    assert!(request.contains("Box<dyn PrimFileListDirReturnPlan + Send>"));
    assert!(!request.contains("dreamvm_term::Term"));
    assert!(!request.contains("ExecutionWord"));
    assert!(!request.contains("PreparedTermBuildPlan"));
    assert!(!request.contains("Capability"));
    let test_seams = rust_item(&kernel, "thread_local! {");
    assert!(test_seams.contains("TEST_SELECTED_PRIM_FILE_LIST_DIR_PREPUBLICATION_REFUSAL"));
    let test_seams_prefix = &kernel[..position(&kernel, "thread_local! {")];
    assert!(test_seams_prefix.ends_with("    feature = \"test-observability\"\n))]\n"));
    assert_eq!(
        kernel
            .matches("take_test_selected_prim_file_list_dir_prepublication_refusal()")
            .count(),
        2
    );
    let terminal = rust_item(
        &kernel,
        "pub(crate) fn install_parked_prim_file_list_dir_return(",
    );
    let return_plan = position(terminal, "request.prepare_return_plan()");
    let supplied_order = position(terminal, "for warning in request.warnings()");
    let current_group_leader = position(terminal, ".group_leader");
    let current_time = position(terminal, "dreamvm_bif_erlang::os_system_time_us()");
    let route = position(terminal, "prepare_resident_delivery_route(&target)");
    let warning_build = position(terminal, "build_off_vm_owned_plan_recoverable(");
    let warning_prepare = position(terminal, "route.prepare_user_message_recover(staged)");
    let refusal = position(
        terminal,
        "take_test_selected_prim_file_list_dir_prepublication_refusal()",
    );
    let return_commit = position(terminal, "install_parked_trap_return(pid, return_plan)");
    let warning_commit = position(
        terminal,
        "commit_prepared_resident_signal_delivery(owner, delivery)",
    );
    assert!(current_group_leader < return_plan);
    assert!(return_plan < supplied_order);
    assert!(supplied_order < route);
    assert!(route < current_time);
    assert!(current_time < warning_build);
    assert!(warning_build < warning_prepare);
    assert!(warning_prepare < refusal);
    assert!(refusal < return_commit);
    assert!(return_commit < warning_commit);
    assert!(!terminal.contains(".rev()"));
    assert!(terminal.contains("Err(Rejection::retry(request))"));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let resolve = rust_item(&drain, "fn resolve_ready_trap_completion(");
    let retry = position(resolve, "disposition.into_retry()");
    let reinstall = position(resolve, "restore_pending_trap_retry(pid, future)");
    let parked = position(
        resolve,
        "return SelectedTrapCompletionSettlement::RetryParked",
    );
    let runnable = position(resolve, "finish_consumed_trap_terminal(pid, terminal)");
    assert!(retry < reinstall);
    assert!(reinstall < parked);
    assert!(parked < runnable);

    let poll = rust_item(&drain, "pub(super) fn resume_completed_traps(");
    let exclude = position(
        poll,
        "retry_exclusions.iter().any(|excluded| excluded == &pid)",
    );
    let parked_status = position(poll, "process.status == ProcessStatus::TrapWaiting");
    let retained_future = position(poll, "process.pending_trap.is_some()");
    let republish = position(poll, "self.kernel.publish_pending_trap(&pid)");
    let next_candidate = republish + position(&poll[republish..], "continue;");
    let fiber = position(poll, "p.flags.is_fiber");
    assert!(exclude < parked_status);
    assert!(parked_status < retained_future);
    assert!(retained_future < republish);
    assert!(next_candidate < fiber);
    assert!(poll.contains("retry_exclusions.push(pid.clone())"));

    let restore_storage = rust_item(
        &resident_store,
        "fn restore_drained_storage(&mut self, drained: Vec<ResidentAddress>)",
    );
    assert!(restore_storage.contains("drained.is_empty()"));
    assert!(restore_storage.contains("self.order.is_empty() && self.members.is_empty()"));
    assert!(restore_storage.contains("self.order = drained"));
    assert_eq!(
        resident_store
            .matches(".restore_drained_storage(published);")
            .count(),
        2
    );

    let slot = rust_item(
        &run_loop,
        "fn run_one_slot(&mut self, outer_drive_loop: bool)",
    );
    let retained = position(slot, "let mut selected_trap_retry_exclusions = Vec::new()");
    let loop_start = position(slot, "\n        loop {");
    assert!(retained < loop_start);
    assert_eq!(
        slot.matches("resume_completed_traps(&mut selected_trap_retry_exclusions)")
            .count(),
        3
    );

    let resources = read(root.join("crates/dreamvm-resources/src/native_trap.rs"));
    let selected_collector = rust_item(
        &resources,
        "pub fn collect_resume_effects<R>(poll: impl FnOnce() -> R) -> R",
    );
    assert!(resources.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub fn collect_resume_effects<R>(poll: impl FnOnce() -> R) -> R"
    ));
    assert!(selected_collector.contains("poll()"));
    assert!(!terminal.contains("TrapResumeSend"));
    assert!(!terminal.contains("ExecutionWord"));
}

#[test]
fn yielding_continuation_resume_has_one_unwind_safe_process_attribution() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let guard = rust_item(&run_loop, "struct ProcessSlotAttributionGuard<'slot> {");
    assert!(guard.contains("&'slot async_bif::AsyncBifVmState"));
    assert!(!guard.contains("DreamPid"));

    let install = rust_item(
        &run_loop,
        "impl<'slot> ProcessSlotAttributionGuard<'slot> {",
    );
    let async_install = position(install, "async_bif::set_slot_pid_only");
    let owner_install = position(install, "resource_registry::set_current_process(pid)");
    assert!(async_install < owner_install);
    assert!(install.contains("async_bif::owning_pid_attribution().is_none()"));

    let cleanup = rust_item(&run_loop, "impl Drop for ProcessSlotAttributionGuard<'_> {");
    let owner_clear = position(cleanup, "resource_registry::clear_current_process()");
    let async_clear = position(cleanup, "async_bif::clear_slot_pid_only");
    assert!(owner_clear < async_clear);

    let resume = rust_item(&run_loop, "if task.interp.has_resident_yielding_bif() {");
    let attribution = position(resume, "ProcessSlotAttributionGuard::install(");
    let continuation = position(resume, "resume_running_yielding_bif(task, &mut heap_scope)");
    let settlement = position(resume, "match yielding_slice");
    assert!(attribution < continuation);
    assert!(continuation < settlement);
}

#[test]
fn owned_role_exception_joins_one_complete_inventory_before_publication() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let terminal = rust_item(
        &kernel,
        "pub(crate) fn install_parked_trap_owned_fresh_exception(",
    );
    let inventory = position(terminal, "RunningRootInventory::new");
    let prepare = position(terminal, "prepare_same_vm_owned_term_term_build(");
    let admission = position(terminal, "inventory.admit(admission)");
    let commit = position(terminal, ".install()");
    let publish = position(
        terminal,
        ".publish_parked_trap_exception(metadata.finish_installed",
    );
    assert!(inventory < prepare);
    assert!(prepare < admission);
    assert!(admission < commit);
    assert!(commit < publish);
    for required in [
        "ProcessStatus::TrapWaiting",
        "pending_trap.is_some()",
        "has_resident_exception()",
        "[owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY]",
        "restore_origin()",
    ] {
        assert!(
            terminal.contains(required),
            "missing owned-role law: {required}"
        );
    }
    for forbidden in ["Term::", "OffHeapTerm", "from_raw", "into_raw", "clone()"] {
        assert!(
            !terminal.contains(forbidden),
            "owned-role exception restored forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn return_and_fresh_exception_publish_only_after_complete_root_admission() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    for (marker, commit, publish) in [
        (
            "fn install_parked_trap_return_with_pg_flush(",
            ".build()",
            "publish_parked_trap_return_build(built)",
        ),
        (
            "pub(crate) fn install_parked_trap_fresh_exception(",
            ".build()",
            ".publish_parked_trap_exception(metadata.finish_installed",
        ),
    ] {
        let terminal = rust_item(&kernel, marker);
        let root_map = position(terminal, ".terminal_term_build_root_map()");
        let inventory = position(terminal, "RunningRootInventory::new");
        let admission = position(terminal, "inventory.admit(admission)");
        let commit = position(terminal, commit);
        let retained = position(terminal, "drop(retained_zero_roots)");
        let publish = position(terminal, publish);
        assert!(root_map < inventory);
        assert!(inventory < admission);
        assert!(admission < commit);
        assert!(commit < retained);
        assert!(retained < publish);
        assert!(terminal.contains("ProcessStatus::TrapWaiting"));
        assert!(terminal.contains("pending_trap.is_some()"));
        assert!(terminal.contains("has_resident_exception()"));
        assert!(!terminal.contains("RootInventory::collect"));
        assert!(!terminal.contains("Term::"));
        assert!(!terminal.contains("OffHeapTerm"));
    }
}

#[test]
fn owned_exception_is_one_same_backing_cohort_before_publication() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let terminal = rust_item(&kernel, "pub(crate) fn install_parked_trap_exception(");
    let split = position(
        terminal,
        "exception.into_resident_install_parts().into_parts()",
    );
    let inventory = position(terminal, "RunningRootInventory::new");
    let prepare = position(terminal, "prepare_same_vm_owned_term_cohort_install(");
    let admit = position(terminal, "inventory.admit(admission)");
    let commit = position(terminal, "prepared.install()");
    let retained = position(terminal, "drop(retained_zero_roots)");
    let publish = position(terminal, ".publish_parked_trap_exception(");
    assert!(split < inventory);
    assert!(inventory < prepare);
    assert!(prepare < admit);
    assert!(admit < commit);
    assert!(commit < retained);
    assert!(retained < publish);
    assert!(terminal.contains("[owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY]"));
    assert!(terminal.contains("&mut outputs[..term_count]"));
    assert!(!terminal.contains("Vec<Term>"));
    assert!(!terminal.contains("OffHeap"));
    assert!(!terminal.contains("RootInventory::collect"));
}

#[test]
fn latch_terminal_is_the_only_runnable_and_queue_publication() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let finish = rust_item(&kernel, "pub(crate) fn finish_parked_trap_resume(");
    for terminal in [
        "ResumeContextTerminal::Returned",
        "ResumeContextTerminal::Raised",
        "ResumeContextTerminal::Failed",
        "ResumeContextTerminal::Unattempted",
    ] {
        assert!(finish.contains(terminal));
    }
    let validate = position(finish, "ProcessStatus::TrapWaiting");
    let direct_validate = position(
        finish,
        "validate_parked_direct_process_bif_resume(terminal)",
    );
    let failure_exception = position(finish, "finish_owner_minted_value");
    let direct_consume = position(finish, "finish_parked_direct_process_bif_resume()");
    let runnable = position(
        finish,
        "resident.process_mut().status = ProcessStatus::Runnable",
    );
    let queued = position(finish, "lease.finish_queued(false)");
    assert!(validate < direct_validate);
    assert!(direct_validate < failure_exception);
    assert!(failure_exception < direct_consume);
    assert!(direct_consume < runnable);
    assert!(runnable < queued);
    assert_eq!(finish.matches("ProcessStatus::Runnable").count(), 1);
    assert_eq!(finish.matches("finish_queued(false)").count(), 1);
    assert!(finish.contains("resume_system_limit"));
    assert!(finish.contains("resume_emergency_nil"));
}

#[test]
fn exit_interrupt_and_real_beam_purge_share_the_body_once_terminal() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let interrupt = rust_item(&drain, "pub(crate) fn interrupt_trap_with_exit_signal(");
    assert!(interrupt.contains("take_pending_trap_for_terminal(pid)"));
    assert!(interrupt.contains("TrapCompletion::Resume(Box::new(InterruptedTrapClosed))"));
    assert!(interrupt.contains("resolve_ready_trap_completion("));
    assert!(!interrupt.contains("finish_parked_trap_resume("));

    let oracle =
        read(root.join("crates/dreamvm-sched/tests/selected_soft_purge_transport_oracle.rs"));
    for required in [
        "fixture_bytes(\"purge_live_frame\")",
        "trapped_exit_waits_for_soft_purge_barrier_then_converts_before_resume",
        "ProcessStatus::TrapWaiting",
        "process.has_pending_observable_exit()",
        "process.has_pending_fatal_exit()",
        "process.reductions - before",
        "assert_portable_atom(&value, \"trapped_false\")",
        "assert_portable_atom(&retry, \"false\")",
    ] {
        assert!(
            oracle.contains(required),
            "missing real trap proof: {required}"
        );
    }
    let fixture = read(root.join("crates/dreamvm-test-fixtures/sources/purge_live_frame.erl"));
    assert!(fixture.contains("code:soft_purge(Mod)"));
    assert!(fixture.contains("{'EXIT', _From, boom} -> trapped_false"));
    assert!(fixture.contains("after 0 ->"));
}

#[test]
fn scheduler_cancellation_retires_the_pending_fiber_under_unwind_containment() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));

    let retire = rust_item(&drain, "fn retire_native_resume_owner<T>(owner: T)");
    assert!(retire.contains("catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))"));
    assert!(retire.contains("catch_unwind(std::panic::AssertUnwindSafe(|| drop(panic_payload)))"));
    assert!(retire.contains("core::mem::forget(second_payload)"));

    let take = rust_item(&drain, "fn take_pending_trap_for_terminal(");
    let remove = position(take, "process.pending_trap.take()");
    let retire_pending = position(take, "retire_native_resume_owner(pending)");
    assert!(remove < retire_pending);
    assert!(!take.contains("drop(pending)"));

    let interrupt = rust_item(&drain, "pub(crate) fn interrupt_trap_with_exit_signal(");
    let fatal = position(interrupt, "p.has_pending_fatal_exit()");
    let selected_cancel = position(interrupt, "self.take_pending_trap_for_terminal(pid)");
    let signal_terminal = position(interrupt, "match self.fold_parked_signals(pid)");
    assert!(fatal < selected_cancel);
    assert!(selected_cancel < signal_terminal);

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let containment = rust_item(
        &kernel,
        "pub(crate) fn contain_running_process_bif_postpublication(",
    );
    let remove = position(containment, "pending_trap.take()");
    let abort = position(containment, "abort_parked_direct_process_bif_trap()");
    let retire = position(containment, "AssertUnwindSafe(|| drop(future))");
    assert!(remove < abort && abort < retire);
}

#[test]
fn direct_process_bif_traps_keep_one_legal_call_and_never_redispatch_on_resume() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let arm = rust_item(&interp, "pub fn arm_direct_process_bif_trap(");
    for required in [
        "ResidentStatelessBifSite::CallExt => !call.tail && call.destination == Register::X(0)",
        "ResidentStatelessBifSite::CallExtOnly",
        "ResidentStatelessBifSite::NifStartBifIntercept",
        "call.tail && call.destination == Register::X(0)",
        "ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => false",
        "prepared_operand_destination_matches(call.destination, call.prepared_destination)",
        "call.has_failure_branch()",
        "call.failure_ip.is_some()",
        "ParkedResidentProcessBifTrapStage::Awaiting",
    ] {
        assert!(
            arm.contains(required),
            "missing direct trap shape law: {required}"
        );
    }

    let invoke = rust_item(&interp, "pub fn invoke_direct_process_bif(");
    let cost = position(invoke, ".selected_cost(call.bif, args)");
    let body = position(invoke, ".dispatch_selected(call.bif, caller");
    let charge = position(invoke, "*fcalls = fcalls.saturating_sub(scaled)");
    assert!(cost < body && body < charge);
    assert_eq!(
        invoke
            .matches(".dispatch_selected(call.bif, caller")
            .count(),
        1
    );

    let result = rust_item(
        &interp,
        concat!("pub fn publish_parked_trap_", "return_build("),
    );
    let publish = position(result, "result.publish_into(slot)");
    let returned = position(
        result,
        "holder.stage = ParkedResidentProcessBifTrapStage::Returned",
    );
    let ordinary = position(result, "*ip = continuation_ip");
    let tail = position(result, "*direct_tail_return_pending = true");
    assert!(publish < returned && returned < ordinary && returned < tail);

    let run = position(
        &interp,
        "pub fn run(mut self) -> Result<ProcessWord, InterpError>",
    );
    let tail_resume = interp
        .rfind("if self.process.direct_tail_return_pending")
        .expect("the dispatcher retains the direct ProcessBIF tail latch");
    let tail_source = &interp[tail_resume..];
    let sentinel = position(tail_source, "// Sentinel / HO-continuation");
    let tail_source = &tail_source[..sentinel];
    let attempt = position(tail_source, "let step = match self.tail_return_step()");
    let save_owner = position(tail_source, "self.save_dispatch_module()");
    let retry = position(tail_source, "return Err(error)");
    let clear = position(
        tail_source,
        "self.process.direct_tail_return_pending = false",
    );
    assert!(run < tail_resume);
    assert!(attempt < save_owner && save_owner < retry && retry < clear);

    let raised = rust_item(
        &interp,
        concat!("pub fn publish_parked_trap_", "exception("),
    );
    assert!(
        position(raised, "*destination = Some(exception)")
            < position(
                raised,
                "holder.stage = ParkedResidentProcessBifTrapStage::Raised",
            )
    );

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let resume = rust_item(&drain, "fn resolve_ready_trap_completion(");
    for forbidden in [
        "invoke_direct_process_bif",
        "dispatch_selected",
        "selected_cost",
        "charge_resident_stateless_bif_cost",
    ] {
        assert!(
            !resume.contains(forbidden),
            "resume replayed direct ProcessBIF work: {forbidden}"
        );
    }
}
