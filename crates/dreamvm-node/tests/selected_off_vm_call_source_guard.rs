//! Source laws for selected off-VM `Node::call` ownership.

use std::fs;
use std::path::PathBuf;

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace().join(path)).expect("guard source exists")
}

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let start = source.find(start).expect("guard start exists");
    let source = &source[start..];
    let end = source.find(end).expect("guard end exists");
    &source[..end]
}

#[test]
fn ingress_carries_only_the_send_safe_semantic_source() {
    let host_op = source("crates/dreamvm-node-substrate/src/host_op.rs");
    let call = between(&host_op, "    Call {", "    /// Wait for one process");
    assert!(call.contains("envelope: OffVmCallSource"));
    assert!(!call.contains("OffHeapTerm"));
    assert!(!call.contains("PreparedTermBuildPlan"));

    let carrier = between(
        &host_op,
        "pub struct OffVmCallSource",
        "impl core::fmt::Debug for OffVmCallSource",
    );
    assert!(carrier.contains("Box<dyn SelectedOffVmCallRecipe>"));
    assert!(host_op.contains("pub trait SelectedOffVmCallRecipe: Send + 'static"));
}

#[test]
fn scheduler_seals_and_builds_behind_one_fifo_cutoff() {
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let holder = between(
        &kernel,
        "struct PendingSelectedOffVmCall",
        "fn off_vm_monitor_target_to_send_dest",
    );
    assert!(holder.contains("Semantic(OffVmCallSource)"));
    assert!(holder.contains("plan: PreparedTermBuildPlan"));
    assert!(holder.contains("Owned(OwnedTerm)"));

    let cutoff = between(
        &kernel,
        "pub(crate) fn selected_host_op_cutoff_active",
        "fn prepare_rust_host_selected_send_preflight_for",
    );
    assert!(cutoff.contains("pending_selected_off_vm_call.is_some()"));
    let drive = between(
        &kernel,
        "pub(crate) fn drive_selected_off_vm_call",
        "fn settle_selected_off_vm_call",
    );
    assert!(drive.contains("source.try_seal()"));
    assert!(drive.contains("build_off_vm_owned_plan_recoverable"));
    assert!(
        drive.contains("Retry {\n                        owned,\n                        plan,")
    );
}

#[test]
fn local_and_remote_publication_preserve_the_exact_source_until_commit() {
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let local = between(
        &kernel,
        "fn settle_selected_off_vm_local_call",
        "fn settle_selected_off_vm_remote_call",
    );
    assert!(local.contains("try_insert_monitored_channel_alias"));
    assert!(local.contains("OwnedMessageEnvelope::new(message.clone()"));
    assert!(local.contains("restore_pending_eval(alias.clone(), sender)"));
    assert!(local.contains("PendingSelectedOffVmCallState::Owned(message)"));

    let remote = between(
        &kernel,
        "fn settle_selected_off_vm_remote_call",
        "fn fail_selected_off_vm_call",
    );
    let monitor = remote
        .find("prepare_off_vm_remote_channel_monitor")
        .expect("monitor capacity is reserved");
    let send = remote
        .find("prepare_owned_dist_off_vm_call_send")
        .expect("send capacity is reserved");
    let visible = remote
        .find("try_insert_channel_alias")
        .expect("reply alias becomes visible");
    assert!(monitor < visible && send < visible);
    assert!(remote.contains("ResidentOwnedSendPayload::from_owned_message(message)"));
}

#[test]
fn monitor_commit_and_durable_head_keep_cancellation_and_queuebusy_ordered() {
    let driver = source("crates/dreamvm-node/src/driver.rs");
    let monitors = between(
        &driver,
        "async fn flush_pending_off_vm_remote_channel_monitors",
        "async fn flush_pending_off_vm_remote_channel_demonitors",
    );
    assert!(monitors.contains("OffVmRemoteAction::Call { payload, admission }"));
    assert!(monitors.contains("commit_off_vm_channel_call(admission, payload)"));

    let head = between(
        &driver,
        "impl SelectedDistSendHead",
        "impl SelectedDistSpawnHead",
    );
    assert!(head.contains("off_vm_call_ref"));
    assert!(head.contains("!scheduler.has_channel_alias(alias)"));
    assert!(head.contains("self.retire_uninstalled()"));
    assert!(head.contains("PreparedFrameAdmissionFailureKind::QueueBusy"));
    assert!(head.contains("SelectedDistSendStage::Prepared {"));
    assert!(head.contains("complete_channel_alias_server_down_owned"));
}
