//! Source guards for selected system-task request, reply, and exit cleanup.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the scheduler crate lives below the workspace root")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace().join(path))
        .unwrap_or_else(|error| panic!("failed to read {path}: {error}"))
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn selected_system_task_bif_preserves_otp_pid_classification() {
    let bif = source("crates/dreamvm-bif-erlang/src/process.rs");
    let selected = bif
        .split_once("fn selected_system_task_kind(")
        .expect("selected system-task parsing remains present")
        .1
        .split_once("// ---------------------------------------------------------------------------\n// erlang:alias")
        .expect("selected system-task BIFs precede aliases")
        .0;
    assert_eq!(
        selected.matches("!process.is_local_pid(&target)").count(),
        2
    );
    assert!(!selected.contains("is_local_pid(&requester)"));
    assert!(selected.contains("ExceptionSpec::Badarg"));
    assert!(selected.contains("select_system_task(target, caller.clone(), kind, 2)"));
    assert!(selected.contains("select_system_task(target, requester, kind, 3)"));

    let process_bif = source("crates/dreamvm-process/src/process_bif.rs");
    let locality = declaration_body(&process_bif, "pub fn is_local_pid(");
    assert!(locality.contains("pid.local_parts(self.residents.identity_domain())"));
}

#[test]
fn selected_system_task_effect_detaches_only_after_return_validation() {
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let prepare = declaration_body(&kernel, "fn prepare_running_selected_process_bif_effect(");
    let compact_prepare = prepare.split_whitespace().collect::<String>();
    assert!(prepare.contains("detach_direct_process_bif_tuple_element"));
    assert!(compact_prepare.contains("request_argument,1,"));
    assert!(prepare.contains("prepare_system_task_reply(request_id, &kind, false)"));
    assert!(prepare.contains("prepare_system_task(roles, requester, kind, failure_reply.take())"));

    let dispatch = declaration_body(&kernel, "pub(crate) fn settle_running_direct_process_bif(");
    let prepare_at = dispatch
        .find("prepare_running_selected_process_bif_effect")
        .expect("the post-call effect is prepared");
    let commit_at = dispatch
        .find("commit_running_selected_process_bif_effect")
        .expect("the validated effect is committed");
    assert!(prepare_at < commit_at);
    assert!(dispatch.contains("PreparedDirectTerminal::ReturnAtom"));
    assert!(dispatch.contains("finish_direct_process_bif_return_atom"));

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let immediate = declaration_body(&interp, "pub fn finish_direct_process_bif_return_atom(");
    let compact_immediate = immediate.split_whitespace().collect::<String>();
    assert!(compact_immediate.contains("scope.atom(atom)"));
    assert!(!immediate.contains("RootInventory"));
    assert!(!immediate.contains("PreparedTermBuildPlan"));

    let direct = declaration_body(&interp, "fn dispatch_direct_process_bif(");
    let validate_at = direct
        .find("invoke_direct_process_bif")
        .expect("the selected process BIF outcome is validated lexically");
    let package_at = direct
        .find("ProcessBifSettlementReady")
        .expect("only a validated terminal and effect leave the lexical call");
    assert!(validate_at < package_at);
}

#[test]
fn selected_system_tasks_bypass_the_legacy_cross_scheduler_control_arm() {
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");
    let apply = declaration_body(&drain, "fn apply_selected_cross_sched_delivery(");
    assert!(apply.contains("control => Ok(Some(control))"));

    let local = declaration_body(&drain, "fn apply_local_cross_sched_signal(");
    assert!(local.contains(
        "| CrossSchedSignal::SystemTask { .. } => {\n                unreachable!(\"selected deliveries settle before the control switch\")"
    ));
    assert!(local.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            CrossSchedSignal::SystemTask {"
    ));

    let resident_ops = source("crates/dreamvm-process/src/resident_ops.rs");
    assert!(resident_ops.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn queue_system_task("
    ));

    let process_bif = source("crates/dreamvm-process/src/process_bif.rs");
    let selection = declaration_body(&process_bif, "pub fn select_system_task(");
    assert!(selection.contains("SelectedProcessBifEffect::SystemTask"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let preparation = declaration_body(&kernel, "fn prepare_running_selected_process_bif_effect(");
    assert!(preparation.contains("SelectedProcessBifEffect::SystemTask"));
    assert!(preparation.contains("prepare_resident_delivery_route(&task_target)"));
    assert!(
        preparation.contains("prepare_system_task(roles, requester, kind, failure_reply.take())")
    );
}

#[test]
fn direct_process_bif_detach_remains_inside_the_complete_running_scope() {
    let inventory = source("crates/dreamvm-sched/src/root_inventory.rs");
    for (declaration, terminal) in [
        (
            "pub(crate) fn detach_direct_process_bif_argument(",
            "interp.detach_direct_process_bif_argument(",
        ),
        (
            "pub(crate) fn detach_direct_process_bif_tuple_element(",
            "interp.detach_direct_process_bif_tuple_element(",
        ),
    ] {
        let body = declaration_body(&inventory, declaration);
        let scope = body
            .find("let RootScope {")
            .expect("the terminal consumes its complete root scope");
        let running = body
            .find("let ExecutionRoots::Running {")
            .expect("the terminal requires a running interpreter");
        let exact_plan = body
            .find("RootCountPlan::running(process, interp, x_extent, y_extent)")
            .expect("the terminal verifies its original root plan");
        let detach = body
            .find(terminal)
            .expect("the enclosed interpreter resolves the lexical source");
        let retain = body
            .find("drop((process, zero, table))")
            .expect("all zero-root owners outlive detachment");
        assert!(scope < running && running < exact_plan && exact_plan < detach && detach < retain);
        for forbidden in [
            "ProcessWord",
            "ExecutionWord",
            "direct_process_bif_argument_word",
            ".x_regs",
        ] {
            assert!(!body.contains(forbidden), "raw source escape: {forbidden}");
        }
    }
}

#[test]
fn selected_system_task_reply_has_typed_retry_and_fatal_preparation() {
    let inbox = source("crates/dreamvm-process/src/inbox.rs");
    let preparation =
        declaration_body(&inbox, "fn prepare_resident_system_task_reply_publication(");
    assert!(preparation.contains("let output = placeholder"));
    assert!(!preparation.contains("Box::new"));
    for retryable in [
        "Allocation(_)",
        "ResidentInboxPublicationReservationRejection::Busy",
    ] {
        assert!(
            preparation.contains(retryable),
            "missing retry: {retryable}"
        );
    }
    for fatal in [
        "RootArity",
        "CounterOverflow",
        "ResidentInboxPublicationReservationRejection::EpochExhausted",
    ] {
        assert!(preparation.contains(fatal), "missing fatal: {fatal}");
    }

    let staged = declaration_body(&inbox, "pub(crate) fn prepare_selected_staged_publication(");
    assert!(staged.contains("ResidentSystemTaskReplyPublicationPreparationFailure::Retry"));
    assert!(staged.contains("ResidentSystemTaskReplyPublicationPreparationFailure::Fatal"));
}

#[test]
fn selected_owner_exit_fails_queued_and_pending_tasks_before_relationships() {
    let table = source("crates/dreamvm-process/src/table.rs");
    let prepare = declaration_body(&table, "pub fn prepare_selected_owner_exit<");
    for required in [
        "prepare_selected_exit_system_tasks",
        "pending_system_gc",
        "pending_system_code_checks",
        "system_task_roots",
        "prepare_system_task_reply(request_id, &task.kind, false)",
    ] {
        assert!(
            prepare.contains(required),
            "missing exit preparation: {required}"
        );
    }

    let lifecycle = declaration_body(
        &table,
        "pub fn commit_prepared_selected_owner_exit_lifecycle(",
    );
    assert!(lifecycle.contains("commit_selected_exit_system_tasks"));
    assert!(lifecycle.contains("rare.pending_system_gc.clear()"));
    assert!(lifecycle.contains("rare.pending_system_code_checks.clear()"));

    let commit = declaration_body(&table, "pub fn commit_selected_owner_exit(");
    let task_at = commit
        .find("for failure in system_task_failures")
        .expect("failed tasks publish through the common close tail");
    let relationship_at = commit
        .find("for publication in publications")
        .expect("relationships publish after failed tasks");
    assert!(task_at < relationship_at);

    let containment = declaration_body(&table, "pub fn contain_prepared_selected_owner_exit(");
    assert!(containment.contains("commit_selected_owner_exit(owner, prepared)"));
}

#[test]
fn foreign_requesters_are_reply_silent_without_retrying_owner_exit() {
    let table = source("crates/dreamvm-process/src/table.rs");
    let route = declaration_body(&table, "fn prepare_selected_owner_exit_publication_route(");
    assert!(route.contains("crate::PidMigrationError::ForeignPid"));
    assert!(route.contains("return Ok(None)"));
}

#[test]
fn selected_service_retry_is_preallocated_exact_and_post_ingress() {
    let store = source("crates/dreamvm-sched/src/resident_store.rs");
    let seat = declaration_body(&store, "fn prepare_seat_inner(");
    assert!(seat.contains("prepare_live_resident_bound(self.index.len().saturating_add(1))"));
    assert!(seat.contains("pending_owner_exit.prepare_insert(slot)"));
    assert!(seat.contains("pending_service.prepare_insert(slot)"));

    let nominate = declaration_body(&store, "pub(crate) fn nominate_pending_service(");
    assert!(nominate.contains("PendingResidentServiceKind::General"));
    assert!(nominate.contains("nominate_pending_service_kind("));
    let coalesce = declaration_body(&store, "fn nominate_pending_service_kind(");
    assert!(coalesce.contains("pending.attempt = pending.attempt.max(attempt)"));
    assert!(coalesce.contains("pending.retry_not_before_ms.min(retry_not_before_ms)"));
    assert!(coalesce.contains("ProcessStatus::Exiting(_) | ProcessStatus::Exited"));

    for exact in [
        declaration_body(&store, "pub(crate) fn renew_pending_service_front("),
        declaration_body(&store, "pub(crate) fn complete_pending_service_front("),
    ] {
        assert!(exact.contains("address != observed.address"));
        assert!(exact.contains("pending_service != Some(observed.retry)"));
    }

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let native = declaration_body(&kernel, "pub(crate) fn drain_native_process_signals(");
    assert!(native.contains("resident_has_pending_owner_exit"));
    assert!(native.contains("!self.resident_has_pending_service"));
    let due = declaration_body(&kernel, "pub(crate) fn pending_resident_service_due(");
    assert!(due.contains("pending_service_front"));
    assert!(!due.contains("take_front"));

    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");
    let selected_drain = drain
        .split_once("/// Drive at most one exact-generation resident action")
        .expect("the selected action consumer remains explicit")
        .1;
    let local = declaration_body(
        selected_drain,
        "pub(super) fn drain_resident_signal_wakeups(",
    );
    assert!(local.contains("pending_resident_action_front"));
    assert!(local.contains("resident_has_pending_owner_exit(&pid)"));
    assert!(local.contains("resident_has_pending_service(&pid)"));
    assert!(local.contains("ResidentStagedDrainOutcome::PendingSpawn"));
    assert!(local.contains("ResidentStagedDrainOutcome::Parked"));
    let owner_exit = local
        .find("resident_has_pending_owner_exit(&pid)")
        .expect("owner exit is the strongest action cutoff");
    let service = local
        .find("resident_has_pending_service(&pid)")
        .expect("an existing Service claim blocks ordinary action work");
    let consume = local
        .find("drain_selected_resident_staging(&pid)")
        .expect("the unblocked exact action reaches the arrival-owner drain");
    assert!(owner_exit < service && service < consume);
    let driver = declaration_body(&drain, "pub(super) fn drain_pending_resident_services(");
    assert!(driver.contains("pending_resident_service_due(now)"));
    assert!(driver.contains("drain_selected_resident_staging"));
    assert!(driver.contains("renew_pending_resident_service"));
    assert!(driver.contains("complete_pending_resident_service"));
    assert!(driver.contains("finish_drained_resident_signal_wakeup(&pid, true)"));

    let wake_policy = declaration_body(&drain, "fn finish_drained_resident_signal_wakeup(");
    assert!(wake_policy.contains("resident_has_pending_service"));
    assert!(wake_policy.contains("service_authority || !service_already_pending"));

    let commit_pending = declaration_body(&store, "pub(crate) fn commit_pending(");
    assert!(commit_pending.contains("prepared.kind == PendingResidentKind::OwnerExit"));
    let owner_exit = commit_pending
        .find("prepared.kind == PendingResidentKind::OwnerExit")
        .expect("owner exit identifies its stronger purpose");
    let clear_index = commit_pending
        .find("remove_pending(PendingResidentKind::Service)")
        .expect("owner exit removes the weaker service index");
    let clear_holder = commit_pending
        .find("pending_service = None")
        .expect("owner exit removes the weaker service holder");
    let publish = commit_pending
        .find("commit_prepared_pending(prepared)")
        .expect("owner exit publishes after clearing Service");
    assert!(owner_exit < clear_index && clear_index < clear_holder && clear_holder < publish);
    assert!(commit_pending.contains("pending_service = None"));

    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    let slot = declaration_body(&run_loop, "fn run_one_slot(");
    assert!(slot.contains("active_kernel.has_pending_resident_service()"));
    assert!(slot.contains("selected_system_task_retry.replace(Some(erl_pid.clone()))"));
    assert!(slot.contains("self.nominate_selected_resident_service(&pid, 0)"));
    let ingress_at = slot
        .find("let inbound_signal_applied = self.drain_scheduler_inbox();")
        .expect("the slot drains its final inbound producer");
    let wake_at = slot[ingress_at..]
        .find("self.drain_resident_signal_wakeups();")
        .map(|offset| ingress_at + offset)
        .expect("the selected action drain follows inbound publication");
    let service_at = slot[wake_at..]
        .find("self.drain_pending_resident_services();")
        .map(|offset| wake_at + offset)
        .expect("due Service drain follows arrival Action settlement");
    let dequeue_at = slot[service_at..]
        .find("kernel.drive_next_beam")
        .map(|offset| service_at + offset)
        .expect("the Store-backed BEAM drive follows both drains");
    assert!(ingress_at < wake_at && wake_at < service_at && service_at < dequeue_at);
}

#[test]
fn selected_service_invariant_diagnostics_preserve_exact_error_variants() {
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");
    for nominate in [
        declaration_body(&drain, "pub(super) fn nominate_selected_resident_service("),
        declaration_body(
            &drain,
            "pub(super) fn nominate_selected_lexical_semantic_service(",
        ),
        declaration_body(
            &drain,
            "pub(super) fn nominate_selected_receive_removal_service(",
        ),
    ] {
        assert!(nominate.contains("{error:?}"));
    }

    let service = declaration_body(&drain, "pub(super) fn drain_pending_resident_services(");
    assert_eq!(service.matches("{error:?}").count(), 5);
}

#[test]
fn selected_process_liveness_uses_transferable_arrival_replies() {
    let bif = source("crates/dreamvm-bif-erlang/src/process.rs");
    let body = declaration_body(&bif, "fn bif_is_process_alive_selected");
    assert!(body.contains("ProcessBifLiveness::Await(wait)"));
    assert!(body.contains("NativeOutcome::TrapFuture"));
    assert!(body.contains("TrapCompletion::Resume"));
    assert!(body.contains("ProcessBifLiveness::Remote"));
    assert!(!body.contains("ProcessBifLiveness::Dead"));

    let process_bif = source("crates/dreamvm-process/src/process_bif.rs");
    let select = declaration_body(&process_bif, "pub fn process_liveness(");
    assert!(select.contains("SelectedProcessBifEffect::ProcessLiveness"));
    assert!(select.contains("ProcessLivenessAck::channel()"));
    for rejected in [
        "ordered_process_liveness",
        "write_process",
        "queue_wakeups",
        "ResolvedPidRouteState::Moving",
    ] {
        assert!(!select.contains(rejected), "forbidden shortcut: {rejected}");
    }

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let prepare = declaration_body(&kernel, "fn prepare_running_selected_process_bif_effect(");
    let reply_at = prepare
        .find("prepare_process_liveness_reply(ack)")
        .expect("the caller reply prepares");
    let request_at = prepare
        .find("prepare_process_boolean_query(query, reply)")
        .expect("the target request prepares");
    assert!(reply_at < request_at);
    let taskless = declaration_body(&kernel, "fn drain_native_process_signals_with_service(");
    assert!(taskless.contains("Signal::ProcessBooleanQuery { query, mut reply }"));
    assert!(taskless.contains("reply.mark_process_liveness_alive()"));
    assert!(taskless.contains("Signal::ProcessLivenessReply { fence }"));
    assert!(taskless.contains("fence.complete()"));
    assert!(taskless.contains("publish_pending_trap(pid)"));
    assert!(!taskless.contains("Signal::ProcessBooleanQuery { ack }"));

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let drain = declaration_body(&interp, "fn drain_signals_inner(");
    assert!(drain.contains("publish_process_liveness_reply(reply, value)"));
    assert!(drain.contains("Signal::ProcessLivenessReply { fence }"));
    assert!(drain.contains("fence.complete()"));
    assert!(drain.contains("publish_pending_trap(caller_erl_pid)"));
    assert!(!drain.contains("Signal::ProcessBooleanQuery { ack }"));

    let table = source("crates/dreamvm-process/src/table.rs");
    let lifecycle = declaration_body(
        &table,
        "pub fn commit_prepared_selected_owner_exit_lifecycle(",
    );
    assert!(lifecycle.contains("commit_selected_exit_process_liveness"));
    let prepare_reply = declaration_body(&table, "pub fn prepare_process_liveness_reply(");
    assert!(prepare_reply.contains("Signal::ProcessLivenessReply"));
    assert!(prepare_reply.contains("fence: ack.into_reply_fence()"));

    let resources = source("crates/dreamvm-resources/src/cross_sched.rs");
    let default_fence = declaration_body(
        &resources,
        "pub fn into_reply_fence(mut self) -> ProcessLivenessReplyFence",
    );
    assert!(default_fence.contains("result: false"));

    let commit = declaration_body(&table, "pub fn commit_selected_owner_exit(");
    assert!(commit.contains("let mut queued_boolean = process_liveness_failures.into_iter()"));
    let liveness_at = commit
        .find("SelectedQueuedExitReplyOrder::ProcessLiveness")
        .expect("owner exit publishes liveness replies in accepted FIFO order");
    let cleanup_at = commit
        .find("cleanup_prepared_selected_owner_exit_metadata")
        .expect("owner exit retains cleanup");
    let relationship_at = commit
        .find("for publication in publications")
        .expect("owner exit retains relationship publication");
    assert!(cleanup_at < liveness_at);
    assert!(liveness_at < relationship_at);
    assert!(commit.contains("queued_boolean.next().is_none()"));

    let inbox = source("crates/dreamvm-process/src/inbox.rs");
    let retire = declaration_body(&inbox, "pub fn retire_selected_process_liveness_request(");
    assert!(retire.contains("&self"));
    assert!(retire.contains("return Err(self)"));
    assert!(!retire.contains("Box::new"));
}
