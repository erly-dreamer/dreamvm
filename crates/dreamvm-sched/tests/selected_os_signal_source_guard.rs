//! Guards the selected VM-global OS-signal fan-out authority.
//!
//! The sans-I/O inbox claims exactly one oldest event and stores recipient
//! progress on that shared front. The scheduler then advances one recoverable
//! semantic-source, route, owned-message, and prepared-publication transition
//! per slot. These checks keep the legacy raw `Term` fan-out default-only and
//! prevent a later event from bypassing an undelivered recipient suffix.

use std::fs;
use std::path::PathBuf;

fn workspace_file(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("test crate lives under workspace/crates")
        .to_path_buf();
    fs::read_to_string(root.join(path)).expect("guarded production source must remain readable")
}

fn function<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let start = source.find(start).expect("guarded function start");
    let tail = &source[start..];
    let end = tail.find(end).expect("guarded function end");
    &tail[..end]
}

#[test]
fn selected_inbox_claims_one_global_front_and_persists_suffix_progress() {
    let source = workspace_file("crates/dreamvm-resources/src/os_signal_inbox.rs");
    let claim = function(
        &source,
        "pub fn claim_front(",
        "/// Whether this VM has an occurrence waiting for delivery.",
    );
    let server = claim
        .find("SelectedOsSignalRecipient::Server(pid)")
        .expect("server snapshot recipient");
    let native = claim
        .find("SelectedOsSignalRecipient::Native(subscriber.pid.clone())")
        .expect("native snapshot recipient");
    let active = claim
        .find("queue.active_claim = Some(claim)")
        .expect("exclusive front claim publication");
    assert!(server < native && native < active);
    assert!(claim.contains("queue.active_claim.is_some() || queue.events.is_empty()"));

    let claim_owner = function(
        &source,
        "impl SelectedOsSignalFrontClaim",
        "impl Drop for SelectedOsSignalFrontClaim",
    );
    assert!(claim_owner.contains("event.next_recipient += 1"));
    assert!(claim_owner.contains("queue.events.pop_front()"));
    let drop_owner = function(
        &source,
        "impl Drop for SelectedOsSignalFrontClaim",
        "struct SubscriptionState",
    );
    assert!(drop_owner.contains("queue.active_claim = None"));
    assert!(
        !drop_owner.contains("push_front") && !drop_owner.contains("pop_front"),
        "claim Drop must expose the queue-owned suffix without reconstruction"
    );
}

#[test]
fn selected_scheduler_retains_every_precommit_stage_and_commits_front_last() {
    let drain = workspace_file("crates/dreamvm-sched/src/run_loop/drain.rs");
    let drive = function(
        &drain,
        "fn drive_pending_selected_os_signal(",
        "pub(crate) fn deliver_async_io_messages(",
    );
    let source = drive.find("PendingSelectedOsSignalState::Source").unwrap();
    let route = drive.find("prepare_resident_delivery_route").unwrap();
    let build = drive.find("build_off_vm_owned_plan_recoverable").unwrap();
    let owned = drive.find("PendingSelectedOsSignalState::Owned").unwrap();
    let token = drive.find("try_from_selected_system_payload").unwrap();
    let prepared = drive.find("prepare_user_message_recover").unwrap();
    let commit = drive
        .find("commit_prepared_resident_signal_delivery")
        .unwrap();
    assert!(source < route && route < build && build < owned);
    assert!(owned < token && token < prepared && prepared < commit);
    assert!(drive.contains("OffVmRecoverableOwnedTermBuildFailure::Retry"));
    assert!(drive.contains("Ok(false)"));
    assert!(drive.contains("retire_panic_contained(incident)"));
    assert!(!drive.contains("Term::"));
    assert!(!drive.contains("deliver_to_mailbox"));

    let settle = function(
        &drain,
        "fn settle_selected_os_signal_recipient(",
        "fn drive_pending_selected_os_signal(",
    );
    let advance = settle.find(".advance()").unwrap();
    let prune = settle.find(".prune_subscriber(").unwrap();
    let commit_front = settle.find(".commit()").unwrap();
    assert!(advance < prune && advance < commit_front);
}

#[test]
fn selected_system_messages_preserve_tokens_and_raw_fanout_is_default_only() {
    let inbox = workspace_file("crates/dreamvm-process/src/inbox.rs");
    let system = function(
        &inbox,
        "pub fn try_from_selected_system_payload(",
        "/// Retain one selected timer payload",
    );
    assert!(system.contains("ResidentStagedSeqTrace::Preserve"));

    let drain = workspace_file("crates/dreamvm-sched/src/run_loop/drain.rs");
    let raw = drain
        .find("if self.env.vm_registries.os_signal_inbox.has_pending()")
        .expect("default OS-signal drain remains");
    let prefix = &drain[..raw];
    assert_eq!(
        prefix.lines().rev().find(|line| !line.trim().is_empty()),
        Some("        #[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    let selected_call = drain
        .find("self.drive_pending_selected_os_signal();")
        .expect("selected bounded driver call");
    assert!(selected_call < raw);

    let process = workspace_file("crates/dreamvm-process/src/table.rs");
    for offset in process.match_indices("pub fn signal_subscribers_for(") {
        let prefix = &process[..offset.0];
        let cfg = prefix
            .lines()
            .rev()
            .take(6)
            .any(|line| line.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
        assert!(cfg, "subscriber snapshot helper must be default-only");
    }
}
