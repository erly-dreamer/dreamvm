//! Source guards for native mailbox semantic authority.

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

fn collect_rust_sources(path: &Path, sources: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
    {
        let path = entry.expect("workspace directory entry").path();
        if path.is_dir() {
            collect_rust_sources(&path, sources);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(path);
        }
    }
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

#[test]
fn scheduler_native_mailbox_callers_use_only_resident_ops() {
    let root = workspace_root();
    let sched_src = root.join("crates/dreamvm-sched/src");
    let mut sources = Vec::new();
    collect_rust_sources(&sched_src, &mut sources);

    let raw_callers: Vec<_> = sources
        .iter()
        .filter(|path| read(path).contains("dreamvm_rust_process::take_native_message("))
        .collect();
    assert!(
        raw_callers.is_empty(),
        "scheduler production code regained the bare-table adapter: {raw_callers:?}"
    );

    let mut semantic_callers: Vec<_> = sources
        .iter()
        .filter_map(|path| {
            let count = read(path)
                .matches("dreamvm_rust_process::take_native_message_with_residents(")
                .count();
            (count != 0).then(|| (path.strip_prefix(&root).unwrap().to_path_buf(), count))
        })
        .collect();
    semantic_callers.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        semantic_callers,
        vec![
            (
                PathBuf::from("crates/dreamvm-sched/src/process_kernel.rs"),
                3,
            ),
            (
                PathBuf::from("crates/dreamvm-sched/src/run_loop/drain.rs"),
                1,
            ),
        ],
        "only the device context, Rust host, and fiber receive-any arms consume this semantic"
    );
}

#[test]
fn native_mailbox_semantic_helper_never_rebinds_storage() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let semantic = rust_item(&source, "pub fn take_native_message_with_residents(");
    assert!(semantic.contains("residents.take_native_mailbox_message(pid)?"));
    assert!(semantic.contains("apply_native_receive_semantics(residents"));
    assert!(!semantic.contains("ProcessTable"));
    assert!(!semantic.contains("ResidentOps::bind"));
    assert!(
        semantic.find("take_native_mailbox_message").unwrap()
            < semantic.find("apply_native_receive_semantics").unwrap(),
        "the owned message and token must be removed before receive semantics apply"
    );

    let adapter = rust_item(&source, "pub fn take_native_message(");
    assert!(adapter.contains("ResidentOps::bind(table, None)"));
    assert!(adapter.contains("take_native_message_with_residents"));
}

#[test]
fn receive_any_ends_the_resident_borrow_before_park_mutation() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let native = rust_item(&kernel, "fn resolve_fiber_wake(");
    let native_recv = &native[native.find("NativeFiberPark::RecvAny(deadline)").unwrap()..];
    let take = native_recv
        .find("take_native_message_with_residents")
        .unwrap();
    assert!(take < native_recv.find("deadline.is_some_and").unwrap());
    assert!(
        take < native_recv
            .find("restore_fiber_park(pid, NativeFiberPark::RecvAny(deadline))")
            .unwrap()
    );

    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let beam = rust_item(&drain, "fn resolve_fiber_wake(");
    let beam_recv = &beam[beam.find("FiberPark::RecvAny { deadline_ms }").unwrap()..];
    let default_recv = &beam_recv[beam_recv
        .find("// Default receive-any owns the mailbox term")
        .expect("default receive-any branch")..];
    let take = default_recv
        .find("take_native_message_with_residents")
        .unwrap();
    assert!(take < default_recv.find("clear_fiber_wake").unwrap());
    assert!(
        take < default_recv
            .find("set_fiber_park(FiberPark::RecvAny")
            .unwrap()
    );

    // The device context names an owner's `ResidentOps` binding, not the
    // storage behind it: the kernel binds once at the drive site with no
    // current resident, because the file-device service drives no slice.
    let declaration = rust_item(&kernel, "pub struct FileDeviceServiceContext<'a, 'scope>");
    assert!(declaration.contains("residents: &'a mut ResidentOps<'scope>"));
    assert!(!declaration.contains("ProcessTable"));

    let drive_site = rust_item(&kernel, "pub(crate) fn drive_file_device_service_with(");
    assert!(drive_site.contains("ResidentAccess::Unleased(residents)"));
    assert!(drive_site.contains("ResidentOps::with_callbacks("));
    assert!(!drive_site.contains("ResidentOps::bind"));

    let context = rust_item(&kernel, "impl FileDeviceServiceContext<'_, '_>");
    assert!(context.contains("take_native_message_with_residents"));
    assert!(!context.contains("dreamvm_rust_process::take_native_message("));
    assert!(!context.contains("ResidentOps::bind"));
}

#[test]
fn selected_native_consumers_retry_the_bounded_detach_before_dispatch() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let resident_ops = read(root.join("crates/dreamvm-process/src/resident_ops.rs"));
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let rust_host = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));

    for required in [
        "ResidentNativeMailboxDetachRequest",
        "ResidentNativeMailboxDetachSession",
        "resident_native_mailbox_detach_generation",
        "ProcessExecutionRootKind::ResidentNativeMailboxDetach",
    ] {
        assert!(
            process.contains(required),
            "missing process-owned detach law: {required}"
        );
    }
    assert!(inventory.contains(
        "ResidentNativeMailboxDetach => (MutableSlots, \"resident_native_mailbox_detach\")"
    ));
    assert!(inventory.contains("ProcessExecutionRootKind::ResidentNativeMailboxDetach"));

    let detach = rust_item(&resident_ops, "fn take_native_mailbox_message_owned_from(");
    for required in [
        "refresh_owned_term_cohort_detach_after_collection",
        "advance_owned_term_cohort_detach",
        "NeedCapacity",
        "NeedResidentSemanticRoot",
        "settle_native_mailbox_detach_operation",
        "take_resident_native_mailbox_detach(request)",
        "commit_resident_receive_candidate(candidate)",
    ] {
        assert!(
            detach.contains(required),
            "missing bounded detach step: {required}"
        );
    }
    assert!(resident_ops.contains("retain_or_cancel_native_mailbox_detach_failure"));
    let take = detach
        .find("take_resident_native_mailbox_detach(request)")
        .expect("Ready takes the exact slot");
    let commit = detach
        .find("commit_resident_receive_candidate(candidate)")
        .expect("Ready removes the exact candidate");
    assert!(take < commit);

    let rust_drive = rust_item(&rust_host, "fn drive_selected_with_residents(");
    let source = rust_drive
        .find("take_native_message_with_residents")
        .expect("RustProcessHost consumes the bounded source");
    let after_source = &rust_drive[source..];
    let retry = after_source
        .find("SelectedRustProcessDriveStop::Retry(rejection)")
        .expect("a Pending or allocation refusal retries");
    let dispatch = after_source
        .find("impl_ref.handle_message_owned(message)")
        .expect("Ready alone reaches the callback");
    assert!(retry < dispatch);

    let file_context = rust_item(&kernel, "impl FileDeviceServiceContext<'_, '_>");
    let source = file_context
        .find("take_native_message_with_residents(residents, pid)")
        .expect("file-device consumes the same bounded source");
    let typed = file_context
        .find("result.map_err(SelectedFileDeviceMailboxTakeFailure::Source)")
        .expect("Pending remains a typed pre-dispatch refusal");
    assert!(source < typed);
    assert!(!file_context.contains("resident_send_detach"));
}

#[test]
fn selected_native_drain_uses_the_resident_publication_transaction() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let start = drain
        .find("// `prim_inet:async_accept/2` completions.")
        .expect("native message drain start");
    let end = drain[start..]
        .find("// Port deliveries.")
        .map(|offset| start + offset)
        .expect("native message drain end");
    let native = &drain[start..end];
    assert_eq!(
        native.matches("publish_selected_message_envelope").count(),
        2
    );
    assert!(native.contains("completion.message"));
    assert!(native.contains("message.message"));
    assert!(!native.contains(".message.into_term()"));

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let envelope = rust_item(&kernel, "pub(crate) fn publish_selected_message_envelope(");
    assert!(envelope.contains("message.into_parts()"));
    assert!(envelope.contains("self.publish_selected_mailbox_payload("));
    assert_eq!(
        envelope.matches("publish_selected_mailbox_payload").count(),
        1,
        "the envelope adapter must delegate exactly once"
    );
    assert!(!envelope.contains("reserve_message_insertion"));
    assert!(!envelope.contains("RunningRootInventory::new"));

    let publication = rust_item(&kernel, "fn publish_selected_mailbox_payload(");
    for required in [
        "reserve_message_insertion",
        "RunningRootInventory::new",
        "install_selected_built_mailbox_message",
        "publish_reserved_messages",
        "cancel_message_insertion",
    ] {
        assert!(
            publication.contains(required),
            "missing publication law: {required}"
        );
    }
    for (required, count) in [
        ("reserve_message_insertion", 2),
        ("RunningRootInventory::new", 2),
        ("publish_reserved_messages", 2),
        ("cancel_message_insertion", 2),
    ] {
        assert_eq!(
            publication.matches(required).count(),
            count,
            "running and taskless publication must each retain {required}"
        );
    }
    assert!(!publication.contains("deliver_to_mailbox"));
    assert!(!publication.contains("InboxEntry"));
}
