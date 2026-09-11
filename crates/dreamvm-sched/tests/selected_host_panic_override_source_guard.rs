//! Source laws for the selected supervised-host panic carrier.

#[test]
fn watcher_panic_crosses_the_host_queue_without_a_term_owner() {
    let substrate = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    let outcome = substrate
        .split_once("pub enum SupervisedHostTaskOutcome")
        .expect("the supervised outcome remains present")
        .1
        .split_once("pub enum SupervisedHostTaskRole")
        .expect("the outcome precedes its lifecycle role")
        .0;
    let selected = outcome
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n        message:")
        .expect("the selected panic field remains feature-selected")
        .1
        .split_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("the default detached reason stays independently selected")
        .0;
    assert!(selected.contains("RustPanicMessage"));
    for forbidden in ["String", "Term", "OffHeapTerm", "OwnedTerm"] {
        assert!(
            !selected.contains(forbidden),
            "selected watcher field leaked {forbidden}"
        );
    }

    let watcher = include_str!("../../dreamvm-host-runtime/src/supervise.rs");
    let selected_bridge = watcher
        .split_once("fn supervised_panic_outcome(")
        .expect("the supervised watcher retains a selected panic bridge")
        .1
        .split_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("the selected bridge precedes its default peer")
        .0;
    assert!(selected_bridge.contains("RustPanicMessage"));
    assert!(selected_bridge.contains("SupervisedHostTaskOutcome::Panicked { message }"));
    for forbidden in ["String", "Term", "OffHeapTerm", "OwnedTerm"] {
        assert!(
            !selected_bridge.contains(forbidden),
            "selected watcher bridge leaked {forbidden}"
        );
    }
}

#[test]
fn selected_classification_does_not_claim_the_deferred_transaction() {
    let kernel = include_str!("../src/process_kernel.rs");
    let classifier = kernel
        .split_once("fn classify_selected_supervised_host_stop(")
        .expect("the selected watcher classifier remains present")
        .1
        .split_once("fn refresh_selected_host_phase(")
        .expect("classification precedes host-phase refresh")
        .0;
    for required in [
        "SelectedSupervisedHostStop::LivePanicked { message }",
        "SelectedSupervisedHostStop::LiveCancelled",
        "SelectedSupervisedHostStop::AuxiliaryDeferred",
        "SelectedSupervisedHostStop::CompleteRetained",
        "SelectedSupervisedHostStop::ReplaceDeferred { message }",
    ] {
        assert!(
            classifier.contains(required),
            "missing classifier law: {required}"
        );
    }
    assert!(!classifier.contains("claim_deferred_selected_owner_exit"));
    assert!(!classifier.contains("deferred_owner_exit.take"));
    assert!(!classifier.contains("term_clone"));
    assert!(!classifier.contains("OffHeapTerm"));
}

#[test]
fn deferred_override_conserves_one_source_across_every_retry_stage() {
    let kernel = include_str!("../src/process_kernel.rs");
    let payload = kernel
        .split_once("enum DeferredOwnerExitOverride")
        .expect("the deferred override payload remains purpose-typed")
        .1
        .split_once("pub(crate) enum PendingSelectedOwnerExitDrive")
        .expect("the payload precedes its bounded driver outcome")
        .0;
    for stage in [
        "Rootless { message: RustPanicMessage }",
        "Owned { reason: Option<OwnedTerm> }",
    ] {
        assert!(payload.contains(stage), "missing retry stage: {stage}");
    }
    assert!(!payload.contains("ResidentBuilt"));

    let claim = kernel
        .split_once("enum ClaimedSelectedOwnerExitWork")
        .expect("the withdrawn retry has one purpose-complete work enum")
        .1
        .split_once("struct DeferredSelectedOwnerExitClaim")
        .expect("the shared retry claim precedes the deferred completion claim")
        .0;
    assert!(claim.contains("Prepare {"));
    assert!(claim.contains("selected: Option<SelectedResidentTerminal>"));
    assert!(claim.contains("DeferredOverride {"));
    assert!(claim.contains("payload: DeferredOwnerExitOverride"));
    assert!(claim.contains("PreparedContainment {"));

    let advance = kernel
        .split_once("fn advance_deferred_owner_exit_override(")
        .expect("the staged override driver remains present")
        .1
        .split_once("pub(crate) struct PreparedSelectedResidentTerminal")
        .expect("the driver precedes the prepared terminal")
        .0;
    for law in [
        "message.clone()",
        "build_live_panic_reason(state.term_domain_lease(), message)",
        "DeferredOwnerExitOverride::Owned",
        "prepared.owner_exit.replace_deferred_reason(replacement)",
        "*reason = Some(replacement)",
        "transition_to_exiting(ExitStatusReason { is_normal: false })",
    ] {
        assert!(advance.contains(law), "missing ownership law: {law}");
    }
    for forbidden in [
        "ProcessHeap",
        "ResidentBuilt",
        "install_pending_owner_exit_built_reason",
        "with_pending_owner_exit_built_reason",
    ] {
        assert!(
            !advance.contains(forbidden),
            "deferred override retained obsolete source stage: {forbidden}"
        );
    }
    assert!(!advance.contains("term_clone"));

    let due = kernel
        .split_once("pub(crate) fn drive_due_pending_owner_exit(")
        .expect("the shared due driver remains present")
        .1
        .split_once("pub(crate) fn finish_prepared_selected_resident_terminal(")
        .expect("the due driver precedes physical close")
        .0;
    assert!(due.contains("due_pending_owner_exit_pid("));
    assert!(due.contains("drain_selected_resident_staging(&due_pid)"));
    assert!(due.contains("advance_claimed_selected_owner_exit("));
    assert!(due.contains("claim.commit_prepared()"));
    assert!(due.contains("advance_deferred_owner_exit_override("));
    assert!(due.contains("claim.commit_override()"));
    assert!(due.contains("claim.repark_override(next_attempt, retry_not_before_ms)"));
    assert!(!due.contains("claim.commit_prepare()"));
    assert!(!due.contains("claim.commit_live_panic()"));
    assert!(!due.contains("drop(claim)"));
}

#[test]
fn retry_claim_and_close_incidents_remain_armed_to_physical_retirement() {
    let kernel = include_str!("../src/process_kernel.rs");
    let claim = kernel
        .split_once("fn claim_due_pending_owner_exit_from_store(")
        .expect("the due claim remains present")
        .1
        .split_once("fn due_pending_owner_exit_pid(")
        .expect("the due claim precedes FIFO observation")
        .0;
    let withdrawal = claim
        .find("claim_pending_owner_exit_front()")
        .expect("the pending index is withdrawn once");
    let armed = claim
        .find("let mut claim = PendingSelectedOwnerExitClaim")
        .expect("the rollback claim arms after withdrawal");
    let validation = claim
        .find("let needs_reason = matches!(")
        .expect("root parity is checked under the armed claim");
    let attachment_take = claim
        .find(".pending_owner_exit\n            .take()")
        .expect("the attachment moves only after arming");
    assert!(withdrawal < armed);
    assert!(armed < validation);
    assert!(validation < attachment_take);
    for required in [
        "pending: Option<PendingSelectedResidentTerminal>",
        "reason: Option<ExitReason>",
        "post_close: Option<SelectedOwnerExitPostClose>",
        "post_prepared: Option<PreparedSelectedResidentTerminal>",
        "claim.pending = pending",
        "claim.reason = reason",
        "restore_claimed_owner_exit_reason(reason)",
    ] {
        assert!(
            kernel.contains(required),
            "missing rollback law: {required}"
        );
    }
    let advance = kernel
        .split_once("fn advance_claimed_selected_owner_exit(")
        .expect("the close handoff remains guarded")
        .1
        .split_once("fn advance_deferred_owner_exit_override(")
        .expect("the close handoff precedes deferred replacement")
        .0;
    let handoff = advance
        .find("prepare_selected_owner_exit_close_on_lease(")
        .expect("lower close construction hands off into the claim");
    let containment = advance[handoff..]
        .find("ClaimedSelectedOwnerExitWork::PreparedContainment")
        .expect("the scheduler arms prepared containment");
    let lifecycle = advance[handoff..]
        .find("commit_prepared_selected_owner_exit_lifecycle(")
        .expect("process lifecycle follows the armed containment carrier");
    assert!(containment < lifecycle);

    let policy = include_str!("../src/run_loop/exit_policy.rs");
    let ordinary = policy
        .split_once("pub(super) fn finish_prepared_selected_process_immediately(")
        .expect("the ordinary close terminal remains present")
        .1
        .split_once("fn finish_contained_prepared_selected_process_immediately(")
        .expect("the ordinary terminal precedes contained cleanup")
        .0;
    let contained = policy
        .split_once("fn finish_contained_prepared_selected_process_immediately(")
        .expect("the contained close terminal remains present")
        .1
        .split_once("/// Drive one bounded FIFO pass")
        .expect("the contained terminal precedes the retry drain")
        .0;
    for terminal in [ordinary, contained] {
        let cleanup = terminal
            .find("self.cleanup_owned_resources(&pid)")
            .expect("external cleanup remains inside the close transaction");
        let retain = terminal
            .find("prepared.retain_preclose_panic(cleanup)")
            .expect("cleanup panic remains attached to the prepared terminal");
        let close = terminal
            .find("let close = std::panic::catch_unwind")
            .expect("the kernel close remains present");
        let node = terminal
            .find("self.io.pending_node_termination = node_reason")
            .expect("node policy remains present");
        let replay = terminal
            .find("std::panic::resume_unwind(payload)")
            .expect("panic replay remains present");
        assert!(cleanup < retain && retain < close && close < node);
        assert!(node < replay);
    }

    let physical = kernel
        .split_once("fn finish_prepared_resident_close(")
        .expect("the common physical-close item remains present")
        .1
        .split_once("/// Test-only close harness")
        .expect("the physical close precedes its focused harness")
        .0;
    let prior = physical
        .find("let mut first = prepared.holder_drop_panic.take()")
        .expect("the prepared incident enters physical close");
    let attachment = physical
        .find("detached.drop_contained()")
        .expect("attachment retirement joins the same incident");
    let close = physical
        .find("close.finish_contained()")
        .expect("resident and directory close physically");
    let retire = physical
        .find("retire_panic_contained(payload)")
        .expect("the contained terminal retires the retained incident");
    assert!(prior < attachment && attachment < close && close < retire);
}
