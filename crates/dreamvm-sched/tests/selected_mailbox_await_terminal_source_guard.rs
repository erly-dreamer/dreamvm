//! Source guards for the selected native mailbox-await terminal.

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
        .unwrap_or_else(|| panic!("missing mailbox-await step: {marker}"))
}

#[test]
fn mailbox_recipe_is_invoked_once_then_only_the_frozen_terminal_retries() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let drive = rust_item(&kernel, "pub(crate) fn drive_selected_mailbox_await(");

    let scan = position(drive, "prepare_next_selected_mailbox_await(");
    let trace = position(drive, "prepare_selected_mailbox_await_receive_trace(");
    let take_recipe = position(
        drive,
        ".take_selected_mailbox_await_recipe(generation, Event::Message)",
    );
    let invoke_recipe = position(drive, "recipe.resume_message(&mut context)");
    let prepared_phase = position(drive, "if phase == Phase::PreparedTerminal");
    let take_request = position(drive, ".take_selected_mailbox_await_request(generation)");
    let retry_destination = position(drive, "context.resume_request(request)");
    assert!(scan < trace);
    assert!(trace < take_recipe);
    assert!(take_recipe < invoke_recipe);
    assert!(invoke_recipe < prepared_phase);
    assert!(prepared_phase < take_request);
    assert!(take_request < retry_destination);
    assert_eq!(
        drive.matches("recipe.resume_message(&mut context)").count(),
        1
    );
    assert_eq!(
        drive
            .matches("recipe.resume_timed_out(&mut context)")
            .count(),
        1
    );
    let selecting_phase = position(drive, "if phase == Phase::SelectingTerminal");
    assert!(retry_destination < selecting_phase);
    assert!(!drive[prepared_phase..selecting_phase].contains("recipe.resume_"));

    let finish = rust_item(&kernel, "fn finish_selected_mailbox_await_resume(");
    assert!(finish.contains("restore_selected_mailbox_await_request(generation, request)"));
    assert!(finish.contains("pending_mailbox_await_trace\n"));
    assert!(finish.contains("PendingResidentReceiveTrace::retire_with_incident"));
}

#[test]
fn mailbox_terminal_prepares_every_fallible_side_before_ordered_publication() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let terminal = rust_item(&kernel, "fn install_selected_mailbox_await_return(");

    let snapshot = position(
        terminal,
        "selected_mailbox_await_cleanup_snapshot(generation)",
    );
    let demonitor = position(
        terminal,
        "prepare_selected_mailbox_await_demonitor(&cleanup_snapshot)",
    );
    let build = position(terminal, "prepare_selected_mailbox_await_return(");
    let refusal = position(
        terminal,
        "take_test_selected_mailbox_await_prepublication_refusal()",
    );
    let take_trace = position(terminal, "task.pending_mailbox_await_trace.take()");
    let validate = position(
        terminal,
        "validate_parked_direct_process_bif_return_prepublication()",
    );
    let trace_commit = position(terminal, "commit_prepared_resident_signal_delivery(");
    let mailbox_commit = position(
        terminal,
        "commit_exact_current_selected_mailbox_await(&pid, generation)",
    );
    let cleanup = position(
        terminal,
        "commit_selected_mailbox_await_cleanup(cleanup, demonitor)",
    );
    let result = position(terminal, "publish_parked_trap_return_build(built.built)");
    let runnable = position(
        terminal,
        "self.process_mut().status = ProcessStatus::Runnable",
    );
    let observation = position(terminal, "TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_COMMITS");
    assert!(snapshot < demonitor);
    assert!(demonitor < build);
    assert!(build < refusal);
    assert!(refusal < take_trace);
    assert!(take_trace < validate);
    assert!(validate < trace_commit);
    assert!(trace_commit < mailbox_commit);
    assert!(mailbox_commit < cleanup);
    assert!(cleanup < result);
    assert!(result < runnable);
    assert!(runnable < observation);
    assert!(terminal.contains("return Err(Rejection::Retry(request));"));
    assert!(terminal.contains("validated mailbox-await destination commits its exact generation"));
    assert!(!terminal.contains("MailboxAwaitResolution"));
    assert!(!terminal.contains("dreamvm_term::Term"));

    let cleanup = rust_item(&kernel, "fn commit_selected_mailbox_await_cleanup(");
    assert!(cleanup.contains("cancel_pending_owned_mailbox_await("));
    for identity in [
        "&caller",
        "&cleanup.target",
        "&cleanup.monitor",
        "&cleanup.reply_alias",
    ] {
        assert!(
            cleanup.contains(identity),
            "remote mailbox cleanup lost exact identity {identity}",
        );
    }
    assert!(!cleanup.contains("cancel_pending_owned_dist_gen_call("));

    let abort = rust_item(&kernel, "fn abort_selected_mailbox_await_send(");
    assert!(abort.contains("cancel_pending_owned_mailbox_await("));
    for identity in [
        "&caller",
        "&completion.target",
        "&completion.monitor_ref",
        "&completion.reply_alias",
    ] {
        assert!(
            abort.contains(identity),
            "prepublication abort lost exact identity {identity}",
        );
    }
}

#[test]
fn mailbox_terminal_test_refusal_is_purpose_specific_and_one_shot() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let seams = rust_item(&kernel, "thread_local! {");
    for required in [
        "TEST_SELECTED_MAILBOX_AWAIT_PREPUBLICATION_REFUSAL: Cell<bool>",
        "TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_ATTEMPTS: Cell<usize>",
        "TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_COMMITS: Cell<usize>",
    ] {
        assert!(
            seams.contains(required),
            "missing confined test seam: {required}"
        );
    }
    assert_eq!(
        kernel
            .matches("take_test_selected_mailbox_await_prepublication_refusal()")
            .count(),
        2
    );
    let take = rust_item(
        &kernel,
        "fn take_test_selected_mailbox_await_prepublication_refusal()",
    );
    assert!(take.contains(".replace(false)"));
    let arm = rust_item(
        &kernel,
        "pub fn test_force_next_selected_mailbox_await_prepublication_refusal()",
    );
    assert!(arm.contains(".replace(true)"));
    assert!(arm.contains("is armed once"));

    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let projection = rust_item(
        &beam,
        "pub fn test_force_next_selected_mailbox_await_prepublication_refusal(&mut self)",
    );
    assert!(projection.contains("claim_test_resident_home"));
    assert!(projection.contains(
        "ProcessKernel::test_force_next_selected_mailbox_await_prepublication_refusal()"
    ));
}

#[test]
fn mailbox_service_keeps_the_process_parked_until_one_terminal_commits() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let wake = rust_item(&drain, "fn finish_drained_resident_signal_wakeup(");
    assert!(wake.contains("process.selected_mailbox_await_status().is_some()"));
    assert!(wake.contains("nominate_selected_receive_removal_service(pid, 0)"));

    let nominate = rust_item(
        &drain,
        "pub(super) fn nominate_selected_receive_removal_service(",
    );
    assert!(nominate.contains("let delay = if attempt == 0 {\n            0"));
    assert!(nominate.contains("selected_owner_exit_retry_delay_ms(attempt)"));
    assert!(nominate.contains("now_ms().saturating_add(delay)"));

    let service = rust_item(&drain, "fn service_selected_mailbox_await(");
    let fold = position(service, "self.fold_parked_signals(pid)");
    let system = position(service, "has_pending_selected_system_tasks");
    let holder = position(service, "selected_mailbox_await_status().is_some()");
    let scan = position(service, "drive_selected_mailbox_await_for(pid)");
    assert!(fold < system);
    assert!(system < holder);
    assert!(holder < scan);
    assert!(service.contains("ParkedFoldOutcome::Terminated"));
    assert!(service.contains("ParkedFoldOutcome::Yielded"));
    assert!(service.contains("service_selected_parked_system_tasks(pid)"));
    assert!(service.contains("SelectedMailboxAwaitDrive::Retry =>"));
    assert!(service.contains("SelectedMailboxAwaitServiceOutcome::Retry"));
    assert!(service.contains("SelectedMailboxAwaitDrive::Progress"));
    assert!(service.contains("SelectedMailboxAwaitServiceOutcome::Progress"));
    assert!(service.contains("SelectedMailboxAwaitDrive::Installed"));
    assert!(service.contains("ensure_beam_queued(pid, false)"));
    assert!(service.contains("terminate_process_immediately"));

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let action = rust_item(&kernel, "fn finish_selected_staged_action_lease(");
    assert!(action.contains("if !action_owned"));
    let drained = position(action, "ResidentStagedDrainTransaction::Drained");
    let exact_holder = position(action, "selected_mailbox_await_status().is_some()");
    let mailbox_flag = position(action, "trap_wants_mailbox");
    let trap = position(action, "pending_trap.is_none()");
    let statuses = position(
        action,
        "ProcessStatus::TrapWaiting | ProcessStatus::Runnable",
    );
    let retain = position(action, "retain_immediate_receive_removal_service()");
    let park = position(action, "process_mut().status = ProcessStatus::TrapWaiting");
    assert!(drained < exact_holder);
    assert!(exact_holder < mailbox_flag);
    assert!(mailbox_flag < trap);
    assert!(trap < statuses);
    assert!(statuses < retain);
    assert!(
        retain < park,
        "Service retention succeeds before status mutation"
    );

    let store = read(root.join("crates/dreamvm-sched/src/resident_store.rs"));
    let retain = rust_item(&store, "fn retain_immediate_service(");
    assert!(retain.contains("pending_owner_exit.is_some()"));
    assert!(retain.contains("deferred_owner_exit.is_some()"));
    assert!(retain.contains("ProcessStatus::Exiting(_) | ProcessStatus::Exited"));
    assert!(retain.contains("pending.kind == PendingResidentServiceKind::General"));
    assert!(retain.contains("kind == PendingResidentServiceKind::General"));
    assert!(retain.contains("pending.kind = PendingResidentServiceKind::General"));

    let pending = rust_item(&drain, "pub(super) fn drain_pending_resident_services(");
    let drive = position(pending, "self.service_selected_mailbox_await(&pid)");
    let complete = position(pending, "complete_pending_resident_service(&observed)");
    let renew = position(pending, "renew_pending_resident_service(&observed");
    assert!(drive < complete);
    assert!(complete < renew);

    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let common_tail = position(&run_loop, "let slot_result = match result {");
    let driven = position(&run_loop, "let driven = match driven {");
    let terminal_retry_clear = run_loop[..driven]
        .rfind("selected_receive_removal_retry.replace(None);")
        .expect("the common selected-terminal handoff clears a stale receive retry");
    let retry_nomination = position(
        &run_loop[driven..],
        "selected_receive_removal_retry.borrow_mut().take()",
    ) + driven;
    assert!(common_tail < terminal_retry_clear);
    assert!(terminal_retry_clear < driven);
    assert!(driven < retry_nomination);
    assert!(run_loop[common_tail..driven].contains(
        "if active_kernel.has_selected_terminal() {\n                    // Some selected terminal paths"
    ));
}
