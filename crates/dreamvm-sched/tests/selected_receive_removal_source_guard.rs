//! Source guards for selected BEAM receive candidate settlement.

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
        .unwrap_or_else(|| panic!("missing receive settlement step: {marker}"))
}

#[test]
fn complete_inventory_is_the_sole_process_term_context_caller() {
    let root = workspace_root();
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let terminal = rust_item(
        &inventory,
        "pub(crate) fn prepare_exact_resident_receive_removal(",
    );
    assert_eq!(
        inventory
            .matches("term_context.prepare_exact_resident_receive_removal(")
            .count(),
        1
    );
    for required in [
        "let ProcessRootScope { process } = process",
        "ExecutionRoots::Running",
        "RootCountPlan::running(process, interp, x_extent, y_extent)",
        ".with_resident_receive_removal_source(request",
        "term_context.prepare_exact_resident_receive_removal(",
        "drop((zero, table))",
    ] {
        assert!(
            terminal.contains(required),
            "missing inventory law: {required}"
        );
    }
    for forbidden in [
        "ExecutionWord",
        "ProcessTable",
        "ResidentOps::bind",
        "*const",
        "*mut",
    ] {
        assert!(
            !terminal.contains(forbidden),
            "purpose terminal exposes forbidden authority: {forbidden}"
        );
    }

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    assert!(!kernel.contains("term_context.prepare_exact_resident_receive_removal("));
    assert!(!kernel.contains("PreparedResidentReceiveSource"));
    assert!(!kernel.contains("detach_prepared_resident_receive_source"));
}

#[test]
fn retry_holder_is_owned_or_scalar_and_retires_under_containment() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let pending = rust_item(&task, "pub(crate) enum PendingResidentReceiveRemoval");
    for forbidden in [
        "ExecutionWord",
        "ProcessTermContext",
        "RunLease",
        "ProcessHeap",
        "&'",
    ] {
        assert!(
            !pending.contains(forbidden),
            "receive retry holder retains forbidden state: {forbidden}"
        );
    }
    assert!(pending.contains("PreparedResidentReceiveRemoval"));
    assert!(pending.contains("PendingResidentReceiveTrace"));

    let trace = rust_item(&task, "pub(crate) struct PendingResidentReceiveTrace");
    assert!(trace.contains("tracer: Option<Pid>"));
    assert!(trace.contains("ResidentSeqTraceReceiveRecipe"));
    assert!(!trace.contains("ExecutionWord"));
    assert!(task.contains("impl Drop for PendingResidentReceiveTrace"));
    assert!(task.contains("retire_panic_contained(incident)"));
}

#[test]
fn trace_publication_precedes_infallible_removal_and_body_resume() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let settle = rust_item(
        &kernel,
        "pub(crate) fn settle_running_resident_receive_removal(",
    );
    let inventory = position(settle, "inventory.prepare_exact_resident_receive_removal(");
    let route = position(settle, "prepare_resident_delivery_route(&tracer)");
    let build = position(settle, "route.prepare_seq_trace_receive(recipe)");
    let publish = position(settle, "commit_prepared_resident_signal_delivery(");
    let remove = position(
        settle,
        "commit_exact_current_receive_removal(&pid, removal)",
    );
    let finish = position(settle, "finish_resident_receive_removal(request)");
    assert!(inventory < route);
    assert!(route < build);
    assert!(build < publish);
    assert!(publish < remove);
    assert!(remove < finish);
    assert!(settle.contains("PendingResidentReceiveRemoval::Prepared"));
    assert!(settle.contains("RunningResidentMaterialization::Retry"));
    assert!(
        !settle.contains("if let Err(failure) = task.interp.finish_resident_receive_removal"),
        "the postpublication IP/barrier commit is an infallible framework invariant"
    );

    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let finish_receive = rust_item(&interp, "pub fn finish_resident_receive_removal(");
    assert!(finish_receive.contains("checked_add(1)"));
    assert!(finish_receive.contains("resident_receive_candidate\n            .take()"));
    assert!(finish_receive.contains("self.ip = next_ip"));
    assert!(!finish_receive.contains(">= request.resume_ip"));
    assert!(!finish_receive.contains("Result<"));
    let loop_rec = rust_item(&interp, "fn op_loop_rec(");
    let selected_loop_rec = loop_rec
        .split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .next()
        .expect("selected loop_rec prefix");
    assert!(selected_loop_rec.contains("reserve_operand_destination(*dst)"));
    assert!(selected_loop_rec.contains("install_exact_current_receive_candidate"));
    assert!(
        position(selected_loop_rec, "reserve_operand_destination(*dst)")
            < position(selected_loop_rec, "install_exact_current_receive_candidate")
    );
    assert!(selected_loop_rec.contains("ResidentReceiveService"));
    assert!(!selected_loop_rec.contains("peek_current_message"));

    let remove_message = rust_item(&interp, "fn op_remove_message(");
    let selected = remove_message
        .split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .next()
        .expect("selected remove_message prefix");
    assert!(selected.contains("ResidentReceiveRemovalRequested"));
    assert!(!selected.contains("consume_current_message_state"));
    assert!(!selected.contains("MsgToken"));
}

#[test]
fn candidate_cutoff_survives_yield_and_capacity_service() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    assert!(interp.contains("fcalls_before_instruction"));
    assert!(interp.contains("e @ InterpError::ResidentReceiveService"));
    assert!(interp.contains("has_active_resident_receive_candidate()"));

    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    assert!(run_loop.contains("selected_receive_removal_retry"));
    assert!(run_loop.contains("complete_receive_removal_service()"));
    assert!(run_loop.contains("PendingResidentMaterialization::ReceiveRemoval"));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    assert!(drain.contains("resident_has_pending_receive_removal_service"));
    assert!(drain.contains("resident_has_staged_high_priority_signal"));
    assert!(drain.contains("PendingResidentServiceKind::ReceiveRemoval"));
}

#[test]
fn trace_outcomes_and_terminal_retirement_are_explicit() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let settle = rust_item(
        &kernel,
        "pub(crate) fn settle_running_resident_receive_removal(",
    );
    for required in [
        "None => None",
        "prepare_selected_receive_event(",
        "Ok(None) =>",
        "Err(()) =>",
        "PendingResidentReceiveRemoval::Prepared",
        "failure.into_recipe()",
        "commit_prepared_resident_signal_delivery(",
        "RunningResidentMaterialization::Fatal(Failure::TracePublication)",
        "RunningResidentMaterialization::Installed",
    ] {
        assert!(
            settle.contains(required),
            "missing receive outcome: {required}"
        );
    }
    assert!(
        position(
            settle,
            "commit_exact_current_receive_removal(&pid, removal)"
        ) < position(
            settle,
            "RunningResidentMaterialization::Fatal(Failure::TracePublication)"
        ),
        "a publication incident closes only after exact message removal"
    );

    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    assert!(task.contains("impl Drop for PendingResidentReceiveTrace"));
    assert!(task.contains("retire_panic_contained(incident)"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    assert!(run_loop.contains("task.interp.abort_resident_receive_candidate()"));
    assert!(run_loop.contains("complete_receive_removal_service()"));
}

#[test]
fn real_beam_fixture_pins_receive_trace_and_body_once() {
    let root = workspace_root();
    let fixture = read(root.join("crates/dreamvm-test-fixtures/sources/seq_trace_events.erl"));
    let oracle = read(root.join("crates/dreamvm-sched/tests/trace_oracle.rs"));
    let expected = read(root.join("crates/dreamvm-sched/tests/oracles/trace_oracle.toml"));

    assert!(fixture.contains("receive"));
    assert!(oracle.contains("fn run_seq_trace(entry_fn: &str)"));
    assert!(oracle.contains("drive_until_exit(&mut sched, &tracee)"));
    assert!(oracle.contains("let events = render_mailbox(&mut sched, &tracer)"));
    assert!(expected.contains("name = \"seq_trace_send_recv\""));
    assert!(expected.contains("{seq_trace,17,{receive,{0,1},$pid,$pid,hello}}"));
}

#[test]
fn selected_gen_call_uses_one_owned_transaction_and_no_legacy_wait() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let holder = rust_item(&task, "pub(crate) struct PendingResidentFiberGenCall");
    for required in [
        "PendingResidentFiberGenCallTarget",
        "PendingResidentFiberGenCallSource",
        "dreamvm_term::Ref",
        "deadline_abs: Option<u64>",
    ] {
        assert!(
            holder.contains(required),
            "missing gen-call holder law: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "Term", "OffHeapTerm", "ProcessTermContext"] {
        assert!(
            !holder.contains(forbidden),
            "gen-call holder regained forbidden authority: {forbidden}"
        );
    }
    assert!(task.contains("impl Drop for PendingResidentFiberGenCall"));
    assert!(!task.contains("pub(crate) fn native_reply("));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let selected = rust_item(&drain, "fn apply_selected_fiber_gen_call(");
    assert!(selected.contains("PendingResidentMaterialization::FiberGenCall"));
    assert!(selected.contains("PendingResidentFiberGenCall::new"));
    for forbidden in [
        "MailboxAwaitState",
        "OffHeapTerm",
        "Term::",
        "wire_out_gen_call",
    ] {
        assert!(
            !selected.contains(forbidden),
            "selected gen-call ingress uses legacy authority: {forbidden}"
        );
    }
}

#[test]
fn gen_call_monitor_and_wait_are_committed_at_the_send_publication_cutoff() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let prepare = rust_item(
        &kernel,
        "pub(crate) fn prepare_running_selected_fiber_gen_call(",
    );
    for required in [
        "build_running_native_send_source",
        "SelectedEncodeRecipe::try_from_borrowed",
        "commit_running_selected_fiber_gen_call",
    ] {
        assert!(
            prepare.contains(required),
            "missing gen-call preparation step: {required}"
        );
    }

    let commit = rust_item(&kernel, "fn commit_running_selected_fiber_gen_call(");
    for required in [
        "try_reserve_selected_process_monitor_origin",
        "try_reserve_selected_process_monitor_target",
        "prepare_resident_delivery_route(&target)",
        "prepare_process_monitor",
        "prepare_process_demonitor",
        "try_waiting_gen_call",
        "PendingResidentSend::native_with_completion",
    ] {
        assert!(
            commit.contains(required),
            "missing gen-call commit step: {required}"
        );
    }
    assert!(
        position(commit, "try_reserve_selected_process_monitor_origin")
            < position(commit, "PendingResidentSend::native_with_completion")
    );
    assert!(
        position(commit, "try_waiting_gen_call")
            < position(commit, "PendingResidentSend::native_with_completion")
    );

    let settle = rust_item(&kernel, "fn finish_prepared_selected_send(");
    let monitor = position(
        settle,
        "self.commit_selected_native_fiber_send_prepublication(task, &mut completion)",
    );
    let ordinary = position(settle, "for event in ordinary");
    let seq = position(settle, "if let Some(event) = seq_trace");
    let payload = seq + position(&settle[seq..], "match payload");
    let wait = position(settle, "finish_selected_native_fiber_send(completion)");
    assert!(monitor < ordinary && ordinary < seq && seq < payload && payload < wait);
    assert!(settle.contains("abort_selected_send_completion"));
    let finish = rust_item(&kernel, "fn finish_selected_native_fiber_send(");
    assert!(finish.contains("PendingNativeFiberSendSuccess::Wait { wait, park }"));
}

#[test]
fn gen_call_reply_selection_precedes_trace_and_exact_removal() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let receive = rust_item(&kernel, "pub(crate) fn drive_selected_fiber_receive(");
    let select = position(receive, "select_same_backing_roles(selected_path)");
    let trace = position(receive, "prepare_resident_delivery_route(&tracer)");
    let remove = position(
        receive,
        "commit_exact_current_fiber_receive_removal(&pid, removal)",
    );
    let resume = position(receive, "Resume::CallFailed(message.into_inner())");
    assert!(select < trace && trace < remove && remove < resume);
    assert!(receive.contains("OwnedTermRoleSelectionRejection::Storage"));
    assert!(receive.contains("PendingResidentFiberReceive::Prepared"));
    assert!(receive.contains("cleanup_selected_fiber_gen_call_monitor"));

    let cleanup = rust_item(&kernel, "fn cleanup_selected_fiber_gen_call_monitor(");
    assert!(cleanup.contains("ResidentCallbackContext::commit_selected_process_demonitor"));
    assert!(cleanup.contains("commit_prepared_resident_signal_delivery"));
    assert!(cleanup.contains("take_selected_process_monitor_origin"));
}

#[test]
fn cross_home_gen_call_routes_monitor_and_cleanup_before_send_visibility() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let origin = rust_item(&process, "pub fn commit_selected_process_monitor_origin(");
    assert!(origin.contains("monitors_out"));
    assert!(origin.contains("OutgoingMonitorTarget::Pid(target)"));
    assert!(!origin.contains("try_reserve"));
    let take = rust_item(&process, "pub fn take_selected_process_monitor_origin(");
    assert!(take.contains("rare_opt_mut()?"));
    assert!(!take.contains("rare_mut()"));

    let table = read(root.join("crates/dreamvm-process/src/table.rs"));
    let monitor = rust_item(&table, "pub fn prepare_process_monitor_with_name(");
    let demonitor = rust_item(&table, "pub fn prepare_process_demonitor(");
    assert!(monitor.contains("Signal::Monitor"));
    assert!(monitor.contains("PreparedResidentSignalBatch::try_identity"));
    assert!(demonitor.contains("Signal::Demonitor"));
    assert!(demonitor.contains("PreparedResidentSignalBatch::try_identity"));

    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let admission = rust_item(
        &task,
        "pub(crate) enum PendingResidentFiberMonitorAdmission",
    );
    for required in [
        "Resident",
        "Option<dreamvm_process::PreparedResidentSignalDelivery>",
        "Distributed",
        "Option<dreamvm_process::PreparedSelectedDistMonitorAdmission>",
        "Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>",
    ] {
        assert!(
            admission.contains(required),
            "missing monitor role: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "Term", "ProcessTermContext", "RunLease"] {
        assert!(
            !admission.contains(forbidden),
            "monitor admission retains forbidden authority: {forbidden}"
        );
    }

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let commit = rust_item(&kernel, "fn commit_running_selected_fiber_gen_call(");
    let prepare_route = position(commit, "prepare_resident_delivery_route(&target)");
    let prepare_monitor = position(commit, "prepare_process_monitor");
    let prepare_demonitor = position(commit, "prepare_process_demonitor");
    let send = position(commit, "PendingResidentSend::native_with_completion");
    assert!(prepare_route < prepare_monitor);
    assert!(prepare_monitor < prepare_demonitor);
    assert!(prepare_demonitor < send);

    let prepublish = rust_item(
        &kernel,
        "fn commit_selected_native_fiber_send_prepublication(",
    );
    assert!(prepublish.contains("commit_selected_fiber_monitor_prepublication("));
    let monitor_commit = rust_item(&kernel, "fn commit_selected_fiber_monitor_prepublication(");
    let origin_commit = position(
        monitor_commit,
        "commit_selected_process_monitor_origin(reply_ref.clone(), target.clone())",
    );
    let monitor_publish = position(monitor_commit, "commit_prepared_resident_signal_delivery(");
    assert!(origin_commit < monitor_publish);

    let settle = rust_item(&kernel, "fn finish_prepared_selected_send(");
    assert!(
        position(
            settle,
            "self.commit_selected_native_fiber_send_prepublication(task, &mut completion)"
        ) < position(settle, "for event in ordinary")
    );
    assert!(kernel.contains("PendingNativeFiberSendSuccess::Deliver("));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let ingress = rust_item(&drain, "fn apply_selected_fiber_gen_call(");
    assert_eq!(
        ingress
            .matches("resident_is_alive_observed(&target)")
            .count(),
        3,
        "PID, local name, and local NameOnNode accept observed local residents"
    );
    assert_eq!(
        ingress
            .matches("PendingResidentFiberGenCallTarget::Pid(target)")
            .count(),
        6,
        "both current-home and cross-home local targets use the resident transaction"
    );
    assert!(ingress.contains("PendingResidentFiberGenCallTarget::RemoteName"));

    let remote = rust_item(
        &kernel,
        "fn commit_running_selected_fiber_remote_name_gen_call(",
    );
    let remote_monitor = position(remote, "prepare_selected_dist_monitor");
    let remote_demonitor = position(remote, "prepare_selected_dist_demonitor");
    let remote_origin = position(remote, "try_reserve_selected_process_monitor_origin");
    let remote_send = position(
        remote,
        "PendingResidentSend::native_remote_registered_with_completion",
    );
    assert!(remote_monitor < remote_demonitor);
    assert!(remote_demonitor < remote_origin);
    assert!(remote_origin < remote_send);

    assert!(monitor_commit.contains("commit_selected_process_name_monitor_origin"));
    assert!(monitor_commit.contains("commit_selected_dist_monitor"));
    let cleanup = rust_item(&kernel, "fn cleanup_selected_fiber_gen_call_monitor(");
    assert!(cleanup.contains("cancel_pending_owned_dist_gen_call"));
    assert!(cleanup.contains("commit_selected_dist_demonitor"));
}

#[test]
fn fiber_receive_uses_one_complete_inventory_and_rootless_retry_holder() {
    let root = workspace_root();
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let terminal = rust_item(
        &inventory,
        "pub(crate) fn prepare_next_exact_resident_fiber_receive(",
    );
    for required in [
        "ExecutionRoots::Running",
        "process.flags.is_fiber",
        "RootCountPlan::running(process, interp, x_extent, y_extent)",
        "term_context.prepare_next_exact_resident_fiber_receive(",
        "drop((interp, zero, table))",
    ] {
        assert!(
            terminal.contains(required),
            "missing fiber root law: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "ProcessTable", "*const", "*mut"] {
        assert!(
            !terminal.contains(forbidden),
            "fiber purpose terminal exposes forbidden authority: {forbidden}"
        );
    }
    assert_eq!(
        inventory
            .matches("term_context.prepare_next_exact_resident_fiber_receive(")
            .count(),
        1,
        "only the complete inventory may invoke the process purpose terminal"
    );

    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let pending = rust_item(&task, "pub(crate) enum PendingResidentFiberReceive");
    for forbidden in [
        "ExecutionWord",
        "ProcessTermContext",
        "ProcessHeap",
        "RunLease",
        "Term",
    ] {
        assert!(
            !pending.contains(forbidden),
            "fiber retry holder retains forbidden authority: {forbidden}"
        );
    }
    for required in [
        "PreparedResidentFiberReceiveRemoval",
        "PendingFiberReceiveMessage",
        "PendingResidentReceiveTrace",
        "PendingFiberReceiveResume",
    ] {
        assert!(
            pending.contains(required),
            "missing fiber holder role: {required}"
        );
    }
    assert!(task.contains("impl Drop for PendingFiberReceiveMessage"));
    assert!(task.contains("impl Drop for PendingFiberReceiveResume"));
}

#[test]
fn fiber_receive_settles_trace_then_removal_then_later_poll() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let drive = rust_item(&kernel, "pub(crate) fn drive_selected_fiber_receive(\n");
    let prepare = position(
        drive,
        "inventory.prepare_next_exact_resident_fiber_receive(",
    );
    let route = position(drive, "prepare_resident_delivery_route(&tracer)");
    let publish = position(drive, "commit_prepared_resident_signal_delivery(");
    let remove = position(
        drive,
        "commit_exact_current_fiber_receive_removal(&pid, removal)",
    );
    let ready = drive
        .rfind("PendingResidentFiberReceive::Ready")
        .expect("postcommit fiber resume installation");
    assert!(prepare < route);
    assert!(route < publish);
    assert!(publish < remove);
    assert!(remove < ready);
    assert!(drive.contains("PendingResidentFiberReceive::Prepared"));
    assert!(drive.contains("SelectedFiberReceiveDrive::Retry"));
    assert!(drive.contains("SelectedFiberReceiveDrive::Parked"));
    assert!(!drive.contains("poll_fiber_trap"));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let poll = rust_item(&drain, "fn poll_fiber_trap(");
    let settle = position(poll, "drive_selected_fiber_receive_for(");
    let installed = position(
        poll,
        "crate::process_kernel::SelectedFiberReceiveDrive::Installed",
    );
    let body = position(poll, "fut.as_mut().poll(&mut noop_cx)");
    assert!(settle < installed);
    assert!(installed < body);
    assert!(poll[installed..body].contains("return;"));
    assert!(poll.contains("nominate_selected_receive_removal_service"));
    assert!(drain.contains("return self.kernel.publish_pending_trap(pid)"));
    assert!(!drive.contains("MailboxAwaitResolution"));
    assert!(!drive.contains("MsgToken"));
}

#[test]
fn fiber_multi_call_preserves_scatter_order_and_exact_gather_ownership() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    for wrapper in [
        "impl Drop for PendingResidentFiberMultiCallUnprepared",
        "impl Drop for PendingResidentFiberMultiCallRequest",
        "impl Drop for PendingResidentFiberMultiCallMonitors",
        "impl Drop for PendingResidentFiberMultiCallOutcomes",
    ] {
        assert!(
            task.contains(wrapper),
            "missing contained holder: {wrapper}"
        );
    }
    let pending = rust_item(&task, "pub(crate) enum PendingResidentFiberMultiCall");
    for forbidden in ["Term", "OffHeapTerm", "ExecutionWord", "MailboxAwaitState"] {
        assert!(
            !pending.contains(forbidden),
            "multi-call ingress retains legacy authority: {forbidden}"
        );
    }

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let scatter = rust_item(
        &kernel,
        "pub(crate) fn prepare_running_selected_fiber_multi_call(",
    );
    let reserve = position(scatter, "try_reserve_exact(count)");
    let envelope = position(scatter, "SelectedEncodeRecipe::try_from_borrowed");
    let send = position(scatter, "PendingResidentSend::native_with_completion(");
    assert!(reserve < envelope);
    assert!(envelope < send);
    assert!(scatter.contains("PendingNativeFiberSendContinuation::MultiCall"));
    assert!(scatter.contains("PendingResidentFiberMultiCall::Scatter(scatter)"));
    assert!(scatter.contains("MultiCallCompletion::Pending"));

    let prepublication = rust_item(
        &kernel,
        "fn commit_selected_native_fiber_send_prepublication(",
    );
    assert!(prepublication.contains("PendingNativeFiberSendContinuation::MultiCall"));
    assert!(prepublication.contains("commit_selected_fiber_monitor_prepublication("));

    let receive = rust_item(&kernel, "pub(crate) fn drive_selected_fiber_receive(");
    let select = position(receive, "source.select_same_backing_roles(selected_path)");
    let publish = position(receive, "commit_prepared_resident_signal_delivery(");
    let remove = position(
        receive,
        "commit_exact_current_fiber_receive_removal(&pid, removal)",
    );
    let cleanup = receive
        .rfind("cleanup_selected_fiber_gen_call_monitor(")
        .expect("postcommit multi-call demonitor cleanup");
    let repark = receive
        .rfind("PendingResidentFiberReceivePurpose::MultiCall")
        .expect("shrinking multi-call wait repark");
    assert!(select < publish);
    assert!(publish < remove);
    assert!(remove < cleanup);
    assert!(cleanup < repark);
    assert!(receive.contains("MultiCallCompletion::Timeout"));
    assert!(receive.contains("Resume::MultiCallDone"));

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let ingress = rust_item(&drain, "fn apply_selected_fiber_multi_call(");
    assert!(ingress.contains("PendingResidentFiberMultiCall::new"));
    assert!(!ingress.contains("MailboxAwaitState"));
    assert!(!ingress.contains("OffHeapTerm"));
}

#[test]
fn selected_fiber_resume_excludes_the_legacy_mailbox_accumulator() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let park = rust_item(&process, "pub enum FiberPark");
    let multi_call = position(park, "MultiCall {");
    let cfg = park[..multi_call]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("the legacy parked multi-call accumulator is default-only");
    assert!(multi_call - cfg < 96);

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    for declaration in [
        "fn wire_out_gen_call(",
        "fn cleanup_fiber_gen_call_monitor(",
        "fn install_fiber_ref_await(",
        "fn resolve_fiber_dest(",
        "fn unwrap_ok_reply(",
        "fn gen_call_reply_outcome(",
        "fn is_gen_call_down(",
        "fn split_gen_call_match(",
        "fn build_multi_call_done(",
    ] {
        let declaration_at = position(&drain, declaration);
        let cfg_at = drain[..declaration_at]
            .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
            .unwrap_or_else(|| panic!("legacy helper lacks default-only cfg: {declaration}"));
        assert!(
            declaration_at - cfg_at < 160,
            "stale cfg before legacy helper: {declaration}"
        );
    }

    let wake = rust_item(&drain, "fn resolve_fiber_wake(");
    assert!(wake.contains("OwnedTerm::portable_atom(erly_symbols::Atom::known(\"noproc\"))"));
    let selected_multi_call = wake.find("FiberPark::MultiCall {");
    if let Some(selected_multi_call) = selected_multi_call {
        let cfg = wake[..selected_multi_call]
            .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
            .expect("the legacy multi-call wake arm is default-only");
        assert!(selected_multi_call - cfg < 96);
    }

    let terminal = rust_item(&drain, "fn take_pending_trap_for_terminal(");
    assert!(terminal.trim_end().ends_with("true\n    }"));

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let receive = rust_item(&kernel, "pub(crate) fn drive_selected_fiber_receive(");
    assert!(receive.contains("cleanup_selected_fiber_gen_call_monitor"));
    assert!(receive.contains("PendingResidentFiberReceivePurpose::MultiCall"));
    assert!(receive.contains("PendingResidentFiberReceive::Ready"));
}
