//! Source guards for the selected Rust-process ownership boundary.

use std::fs;
use std::path::PathBuf;

fn crate_source(relative: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(root.join(relative)).expect("read guarded source")
}

fn workspace_source(relative: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_path_buf();
    fs::read_to_string(root.join(relative)).expect("read guarded workspace source")
}

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, tail) = source.split_once(start).expect("stable start marker");
    let (body, _) = tail.split_once(end).expect("stable end marker");
    body
}

#[test]
fn selected_host_uses_owned_callbacks_and_one_lease_bound_mailbox_terminal() {
    let trait_source = crate_source("src/trait_def.rs");
    assert!(trait_source.contains("fn handle_message_owned(&mut self, msg: OwnedTerm)"));
    assert!(
        trait_source.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message"
        )
    );

    let host = crate_source("src/host.rs");
    let selected_take = between(
        &host,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n#[doc(hidden)]\npub fn take_native_message_with_residents(\n    residents: &mut ResidentOps<'_>",
        "\n}\n\n// ---------------------------------------------------------------------------",
    );
    assert!(selected_take.contains("take_native_mailbox_message_owned(pid)"));
    assert!(!selected_take.contains("ExecutionWord"));
    assert!(!selected_take.contains("MsgToken"));
    assert!(!selected_take.contains("ProcessTable"));

    let selected_drive = between(
        &host,
        "fn drive_selected_with_residents(",
        "\n    /// Convert a caught `handle_message` panic",
    );
    assert!(selected_drive.contains("impl_ref.handle_message_owned(message)"));
    assert!(selected_drive.contains("SelectedRustProcessDriveStop::Retry(rejection)"));
    assert!(!selected_drive.contains("handle_message(msg)"));

    let scheduler = workspace_source("crates/dreamvm-sched/src/process_kernel.rs");
    let selected_scheduler_drive = between(
        &scheduler,
        "/// Drive selected Rust hosts through the sole current-resident term scope.",
        "\n    /// Drive the nonresident file-device service",
    );
    assert!(selected_scheduler_drive.contains("with_exact_resident"));
    assert!(selected_scheduler_drive.contains("ProcessTermContext::new(&mut heap_scope)"));
    assert!(selected_scheduler_drive.contains("with_callbacks_with_current_heap"));
    assert!(selected_scheduler_drive.contains("|residents| host.drive(residents)"));
    assert!(!selected_scheduler_drive.contains("ProcessTable"));
    assert!(!selected_scheduler_drive.contains("ExecutionWord"));
    assert!(!selected_scheduler_drive.contains("MsgToken"));
}

#[test]
fn selected_spawn_publishes_only_after_native_candidate_preparation() {
    let spawn = crate_source("src/spawn.rs");
    let selected = between(
        &spawn,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    {",
        "\n    }\n}",
    );
    let reserve = selected
        .find("reserve_direct_process(opts)")
        .expect("reserve");
    let prepare = selected
        .find("prepare_native_child")
        .expect("private native preparation");
    let publish = selected.find("reserved.publish(table)").expect("publish");
    assert!(reserve < prepare && prepare < publish);
    assert!(!selected.contains("try_spawn"));
    assert!(!selected.contains("get_mut"));
}

#[test]
fn process_terminal_retains_a_bounded_generation_until_ready() {
    let process = workspace_source("crates/dreamvm-process/src/process.rs");
    for required in [
        "resident_native_mailbox_detach_generation: u64",
        "resident_native_mailbox_detach: Option<(\n        crate::ResidentNativeMailboxDetachRequest,",
        "pub fn prepare_resident_native_mailbox_detach_slot(",
        "pub fn with_resident_native_mailbox_detach_mut<R>(",
        "pub fn take_resident_native_mailbox_detach(",
        "pub fn cancel_resident_native_mailbox_detach(",
        "ProcessExecutionRootKind::ResidentNativeMailboxDetach",
    ] {
        assert!(
            process.contains(required),
            "missing bounded slot law: {required}"
        );
    }

    let resident_ops = workspace_source("crates/dreamvm-process/src/resident_ops.rs");
    let terminal = between(
        &resident_ops,
        "fn take_native_mailbox_message_owned_from(",
        "\n\nimpl<'a> ResidentOps<'a>",
    );
    for required in [
        "start_owned_term_cohort_detach",
        "install_resident_native_mailbox_detach",
        "ResidentNativeMailboxTakeFailure::Pending",
        "refresh_owned_term_cohort_detach_after_collection",
        "advance_owned_term_cohort_detach",
        "NeedCapacity",
        "NeedResidentSemanticRoot",
        "take_resident_native_mailbox_detach(request)",
        "finish_owned_term_cohort_detach",
        "commit_resident_receive_candidate(candidate)",
    ] {
        assert!(
            terminal.contains(required),
            "missing bounded terminal law: {required}"
        );
    }
    let take = terminal
        .find("take_resident_native_mailbox_detach(request)")
        .expect("ready takes the exact generation");
    let finish = terminal[take..]
        .find("finish_owned_term_cohort_detach")
        .map(|offset| take + offset)
        .expect("ready finishes the retained cohort");
    let commit = terminal[finish..]
        .find("commit_resident_receive_candidate(candidate)")
        .map(|offset| finish + offset)
        .expect("ready commits the exact inbox candidate");
    assert!(take < finish && finish < commit);
    assert!(resident_ops.contains("retain_or_cancel_native_mailbox_detach_failure"));

    let inbox = workspace_source("crates/dreamvm-process/src/inbox.rs");
    assert!(!inbox.contains("try_take_current_resident_message"));
    assert!(!inbox.contains("ResidentNativeReceiveTokenDisposition"));

    let public_terminal = between(
        &resident_ops,
        "pub fn take_native_mailbox_message_owned(",
        "\n    /// Advance a resident's selective-receive save position.",
    );
    assert!(public_terminal.contains("Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>"));
    assert!(!public_terminal.contains("ExecutionWord"));
    assert!(!public_terminal.contains("ResidentInboxMsgToken"));
}
