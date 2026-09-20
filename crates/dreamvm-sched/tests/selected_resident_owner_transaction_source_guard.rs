//! Source contract for the selected resident owner transaction.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate lives below the workspace root")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source remains readable")
}

fn body<'a>(source: &'a str, declaration: &str) -> &'a str {
    let start = source
        .find(declaration)
        .expect("guarded declaration remains");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded declaration has a body");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("guarded declaration closes")
}

#[test]
fn selected_scheduler_has_no_persistent_raw_wake_authority() {
    let beam = source("crates/dreamvm-sched/src/beam.rs");
    for field in ["wakeups_scratch:", "signal_wakeups_scratch:"] {
        let at = beam.find(field).expect("default scratch remains");
        let prefix = &beam[at.saturating_sub(96)..at];
        assert!(prefix.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
    }

    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    assert_eq!(
        run_loop
            .matches("fn drain_slot_local_message_wakeups(")
            .count(),
        1
    );
    assert_eq!(
        run_loop
            .matches("fn drain_slot_local_signal_wakeups(")
            .count(),
        1
    );
    assert!(!run_loop.contains("slot.wakeups_scratch"));
    assert!(!run_loop.contains("slot.signal_wakeups_scratch"));
}

#[test]
fn action_lifecycle_is_exact_and_blocks_false_quiescence() {
    let store = source("crates/dreamvm-sched/src/resident_store.rs");
    assert!(store.contains("PendingResidentKind::Action => !self.pending_action.order.is_empty()"));
    assert!(store.contains("PendingResidentKind::Action => &mut self.pending_action"));
    assert!(store.contains("self.pending_action.remove(slot)"));
    assert!(store.contains("pending_address.route = Some(RouteEpoch::INITIAL)"));
    let front = body(&store, "pub(crate) fn pending_action_front_pid(");
    assert!(front.contains("prevalidate_address(address)"));
    assert!(front.contains(".expect("));
    assert!(!front.contains(".ok()?"));

    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    let empty = body(&run_loop, "fn finish_empty_run_queue(");
    let action = empty
        .find("pending_resident_action_front")
        .expect("Action gate");
    let fence = empty
        .find("finish_quiescence_fences")
        .expect("quiescence gate");
    let drained = empty.rfind("RunResult::Drained").expect("Drained terminal");
    assert!(action < fence && fence < drained);

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let current = body(&kernel, "fn drain_current_selected_staging(");
    for terminal in [
        "return ActiveSelectedStagingDrain::Drained {\n                preclose_panic: None,",
        "return ActiveSelectedStagingDrain::Drained { preclose_panic };",
        "return ActiveSelectedStagingDrain::Fatal(containment);",
    ] {
        let terminal = current.find(terminal).expect("selected drain terminal");
        let prefix = &current[..terminal];
        let action = prefix
            .rfind("complete_current_pending_action()")
            .expect("the selected terminal completes its Action");
        let guard = prefix[..action]
            .rfind("has_current_pending_action()")
            .expect("the selected terminal first checks Action ownership");
        assert!(guard < action);
    }
    assert!(
        current
            .matches("return ActiveSelectedStagingDrain::Fatal(containment);")
            .count()
            >= 2,
        "preparation and post-build fatal terminals share the guarded Action close law"
    );
}

#[test]
fn exact_semantic_actions_mutate_under_status_derived_leases() {
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let timeout = body(&kernel, "fn settle_selected_receive_timeout(");
    assert!(timeout.contains("with_rescheduled_resident_mut"));
    assert!(timeout.contains("process.receive_timer.as_ref() != Some(timer_ref)"));
    assert!(timeout.contains("process.status = ProcessStatus::Runnable"));

    let commit = body(&kernel, "fn commit_postlease_reconcile(");
    assert!(commit.contains("ResidentPostleaseReconcileCause::ReleaseSuspend { suspender }"));
    assert!(commit.contains("write_exact_process_by_status(address"));
    assert!(!commit.contains("prepared_resident_pid"));
    assert!(!commit.contains("write_process_by_status"));
    assert!(commit.contains("ResidentPostleaseReconcileCause::AutoloadReady"));
    assert!(commit.contains("ResidentPostleaseReconcileCause::ReleaseDistBusyHold { port }"));

    let autoload = body(&kernel, "fn publish_selected_autoload_ready(");
    let resolve = autoload
        .find("resolve_route(target)")
        .expect("autoload wake first classifies routed ownership");
    let direct = autoload
        .find("Err(dreamvm_process::PidMigrationError::RoutesDisabled)")
        .expect("the route-disabled single-scheduler profile has a local wake path");
    let local = autoload[direct..]
        .find("with_rescheduled_resident_mut(target")
        .map(|offset| direct + offset)
        .expect("the route-disabled fallback derives local run-lane membership");
    let routed = autoload
        .find("PreparedResidentPostleaseReconcile::autoload_ready(route)")
        .expect("route-enabled ownership keeps the exact-generation action");
    assert!(resolve < direct && direct < local && local < routed);
    assert_eq!(
        autoload
            .matches("PidMigrationError::RoutesDisabled")
            .count(),
        1,
        "only the explicitly route-disabled topology may use the local fallback"
    );

    let exact = body(&kernel, "fn write_exact_process_by_status");
    assert!(
        exact.contains("ResidentAccess::Current(resident) if resident.is_current_address(address)")
    );
    assert!(exact.contains("with_peer_process_address_mut(address"));
    assert!(exact.contains("with_resident_address_disposed(address"));
    assert!(exact.contains("apply_status_disposed"));

    let unlink_start = kernel
        .find("Signal::Unlink { from, id } => {")
        .expect("Unlink arm");
    let unlink_tail = &kernel[unlink_start..];
    let unlink_end = unlink_tail
        .find("Signal::UnlinkAck { from, id } => {")
        .expect("UnlinkAck arm follows Unlink");
    let unlink = &unlink_tail[..unlink_end];
    assert!(unlink.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                    let _ = self\n                        .with_rescheduled_resident_mut"
    ));
    assert!(
        unlink.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n                    {"
        )
    );
    assert!(
        unlink.contains("let should_wake = self\n                            .with_resident_mut")
    );
    assert!(unlink.contains("self.queue_wakeup(from.clone());"));
}

#[test]
fn visible_send_tails_are_infallible_and_yield_when_ingress_is_retained() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let validate = body(&interp, "pub fn validate_selected_send_completion(");
    assert!(validate.contains(".x_regs\n            .get(1)"));
    assert!(
        validate
            .contains("SelectedSendSite::Opcode | SelectedSendSite::External { tail: false, .. }")
    );
    assert!(validate.contains(".checked_add(1)"));
    assert!(validate.contains("SelectedSendSite::External { tail: true, .. }"));
    assert!(validate.contains("self.direct_tail_return_pending"));
    let complete = body(&interp, "pub fn complete_selected_send(");
    assert!(!complete.contains("Result<"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let finish = body(&kernel, "fn finish_prepared_selected_send(");
    let validation = finish
        .find("validate_selected_send_completion")
        .expect("full send completion validation");
    let publication = finish
        .find("postpublication_containment")
        .expect("publication gate");
    assert!(validation < publication);
    assert!(finish.contains("PendingResidentSendOutcome::BeamYield"));
    assert!(finish.contains("prepare_runtime_debugger_send_completion"));
    let current_fold = finish
        .find("if !self.has_current_resident_action()")
        .expect("self-send tests exact Action ownership before folding");
    let drain = finish
        .find("self.drain_current_selected_staging(task, heap_scope)")
        .expect("self-send drains its Action before another opcode");
    assert!(current_fold < drain);
}

#[test]
fn routed_wake_callback_panics_are_postcommit_incidents_not_refusals() {
    let table = source("crates/dreamvm-process/src/table.rs");
    let finish = body(&table, "fn finish_prepared_arrival_notice(");
    assert!(finish.contains("catch_unwind"));
    assert!(finish.contains(".err()"));
    let publish = body(&table, "fn commit_selected_routed_publication<");
    let payload = publish
        .find("let claim = publish(commit)")
        .expect("payload commit");
    let notice = publish
        .find("notice_commit.commit()")
        .expect("arrival notice commit");
    let activity = notice
        + publish[notice..]
            .find("outbox.record_activity()")
            .expect("source activity commit");
    let wake = activity
        + publish[activity..]
            .find("finish_prepared_arrival_notice(home)")
            .expect("wake callback");
    let incident = publish
        .find("contain_selected_routed_wake_incident")
        .expect("incident observation");
    assert!(payload < notice && notice < activity && activity < wake && wake < incident);
    assert!(!publish[incident..].contains('?'));
}

#[test]
fn action_waits_park_without_consuming_finite_slot_budgets() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let drive = body(&boot, "fn drive_until_exit(");
    assert!(drive.contains("let result = loop"));
    assert!(drive.contains("RunResult::ResidentActionWait(_)"));
    assert!(drive.contains("park_for_io_public"));

    let beam = source("crates/dreamvm-sched/src/beam.rs");
    let shutdown = body(&beam, "fn apply_kernel_shutdown_hooks_inner(");
    assert!(shutdown.contains("let result = loop"));
    assert!(shutdown.contains("RunResult::ResidentActionWait(_)"));
    assert!(shutdown.contains("park_for_io(10)"));
}
