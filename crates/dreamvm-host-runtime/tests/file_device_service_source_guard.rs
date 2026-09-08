//! Source guards for the nonresident file-device service boundary.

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
        .expect("dreamvm-host-runtime must remain under <workspace>/crates")
        .to_path_buf()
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
fn file_device_driver_cannot_reenter_resident_host_authority() {
    let source = read(
        workspace_root()
            .join("crates")
            .join("dreamvm-host-runtime")
            .join("src")
            .join("file_host.rs"),
    );
    let driver = rust_item(&source, "pub struct FileDeviceDriver");
    assert!(!driver.contains("supervisor_pid"));

    let implementation = rust_item(&source, "impl FileDeviceServiceDriver for FileDeviceDriver");
    for forbidden in [
        "fn pid(",
        "fn exit(",
        "ProcessTable",
        "DriveRustProcess",
        "install_rust_host",
    ] {
        assert!(
            !implementation.contains(forbidden),
            "file-device service regained resident authority: {forbidden}"
        );
    }
    assert!(!source.contains("impl DriveRustProcess for FileDeviceDriver"));

    let install = rust_item(&source, "pub fn install_file_server_2");
    assert!(install.contains("admit_root_rust_host("));
    assert!(install.contains("install_file_device_service(Box::new(device_driver)"));
}

#[test]
fn scheduler_context_exposes_only_device_mailbox_semantics() {
    let source = read(
        workspace_root()
            .join("crates")
            .join("dreamvm-sched")
            .join("src")
            .join("process_kernel.rs"),
    );
    let context = rust_item(&source, "impl FileDeviceServiceContext<'_, '_>");
    for required in [
        "publish_reserved_mailbox",
        "mailbox_is_resident",
        "take_mailbox_message",
    ] {
        assert!(
            context.contains(required),
            "missing device semantic operation: {required}"
        );
    }
    for forbidden in [
        "pub fn process_table",
        "pub fn resident_ops",
        "pub fn terminate_process",
        "pub fn spawn",
    ] {
        assert!(
            !context.contains(forbidden),
            "device context exposed raw resident authority: {forbidden}"
        );
    }

    let kernel = rust_item(&source, "pub struct ProcessKernel");
    assert!(kernel.contains("host_attachments: HostAttachmentStore"));
    assert!(!kernel.contains("rust_hosts: Vec<Box<dyn"));
    assert!(kernel.contains("file_device_service: Option<Box<dyn FileDeviceServiceDriver>>"));
}

#[test]
fn selected_file_server_and_device_callbacks_consume_exact_owned_sources() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-host-runtime/src/file_host.rs"));
    let host = rust_item(
        &source,
        "impl dreamvm_rust_process::RustProcess for SupervisedFileHost",
    );
    assert!(
        host.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(host.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));
    let selected_callback = rust_item(host, "fn handle_message_owned(");
    assert!(selected_callback.contains("self.pending.track(msg)"));
    for forbidden in ["OffHeapTerm", "detach(", "DreamTerm", "dream_to_etf"] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected file-server callback retained raw authority: {forbidden}"
        );
    }

    assert!(source.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\ntype FileMailboxTerm = OwnedTerm;"
    ));
    let conversion = rust_item(&source, "fn file_mailbox_to_etf(");
    assert!(conversion.contains("owned_to_etf(term)"));
    assert!(conversion.contains("dream_to_etf(term.as_term())"));

    let driver = rust_item(&source, "pub struct FileDeviceDriver");
    assert!(driver.contains("pending_selected_message"));
    let pending = rust_item(&source, "struct PendingSelectedFileDeviceMessage");
    assert!(pending.contains("message: Option<OwnedTerm>"));
    assert!(pending.contains("settlement: Option<SelectedFileDeviceReceiveSettlement>"));
    let lifecycle = rust_item(&source, "fn apply_lifecycle(");
    assert!(lifecycle.contains("pending_selected_message = None"));

    let implementation = rust_item(&source, "impl FileDeviceServiceDriver for FileDeviceDriver");
    assert!(implementation.contains("context.take_mailbox_message(&pid)"));
    assert!(implementation.contains("SelectedFileDeviceReceiveSettlement::new("));
    assert!(implementation.contains("message.clone()"));
    assert!(implementation.contains("restore_pending_receive_settlement"));
    assert!(implementation.contains("commit_pending_receive_settlement"));
    let retained = implementation
        .find("pending.settlement.is_some()")
        .expect("selected trace gate");
    let callback = implementation[retained..]
        .find("self.device_msg_tx.send((pid, message))")
        .map(|offset| retained + offset)
        .expect("one-time selected device callback");
    assert!(
        retained < callback,
        "receive settlement must precede callback"
    );
}

#[test]
fn selected_file_device_trace_retry_retains_source_and_recipe() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let context = rust_item(&kernel, "impl FileDeviceServiceContext<'_, '_>");
    for required in [
        "lease_pid(pid)",
        "with_exact_resident(",
        "ProcessTermContext::new",
        "take_native_message_with_residents(residents, pid)",
        "lease.finish_parked()",
    ] {
        assert!(
            context.contains(required),
            "selected device take lacks exact-resident step: {required}"
        );
    }

    let settle = rust_item(&kernel, "fn settle_selected_file_device_receive(");
    for required in [
        "prepare_selected_receive_event(",
        "prepare_resident_delivery_route(&tracer)",
        "prepare_seq_trace_receive(recipe)",
        "recipe: error.into_recipe()",
        "commit_prepared_resident_signal_delivery(",
    ] {
        assert!(
            settle.contains(required),
            "selected device settlement lacks retry-safe step: {required}"
        );
    }

    let drive = rust_item(&kernel, "/// Drive selected file devices");
    assert!(drive.contains("take_pending_receive_settlement()"));
    assert!(drive.contains("settle_selected_file_device_receive(pending)"));
    assert!(drive.contains("restore_pending_receive_settlement(pending)"));
    assert!(drive.contains("commit_pending_receive_settlement()"));
    let closed = drive
        .find("if service.is_closed()")
        .expect("close terminal");
    let settlement = drive
        .find("take_pending_receive_settlement()")
        .expect("receive settlement");
    assert!(
        closed < settlement,
        "service close must retire retained work before trace settlement"
    );
    for forbidden in ["Task", "RootInventory", "run_loop", "HostOp::Send"] {
        assert!(
            !settle.contains(forbidden),
            "file-device trace settlement widened authority: {forbidden}"
        );
    }
}

#[test]
fn selected_file_replies_and_device_sends_use_common_semantic_authority() {
    let root = workspace_root();
    let file = read(root.join("crates/dreamvm-host-runtime/src/file_host.rs"));
    let substrate = read(root.join("crates/dreamvm-node-substrate/src/lib.rs"));
    let host_op = read(root.join("crates/dreamvm-node-substrate/src/host_op.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));

    let drive = rust_item(&file, "async fn drive(");
    assert!(drive.contains("DreamSubstrateTx::with_resident_bootstrap_pid("));

    let observing = rust_item(&file, "impl NodeSubstrate for DeviceObservingTx<'_>");
    let send = rust_item(observing, "fn send(");
    assert!(send.contains("self.inner.send(target, message)"));
    let reply = rust_item(observing, "fn reply_gen_call(");
    assert!(reply.contains("self.inner.reply_gen_call(envelope, reply)"));

    let substrate_impl = rust_item(&substrate, "impl NodeSubstrate for DreamSubstrateTx");
    let send = rust_item(substrate_impl, "fn send(");
    assert!(send.contains("self.push_selected_send(dest, &message)"));
    let reply = rust_item(substrate_impl, "fn reply_gen_call(");
    assert!(reply.contains("self.push_selected_send(dest, &message)"));
    let selected = rust_item(&substrate, "fn push_selected_send(");
    assert!(selected.contains("SelectedHostSendSource::from_etf"));
    assert!(selected.contains("send_host_source(self.send_from(), dest, source)"));
    assert!(selected.contains("map_err(|source|"));
    assert!(selected.contains("drop(source)"));

    let lane = rust_item(&substrate, "fn send_host_source(");
    assert!(lane.contains("sender.send_selected_host_source(subject, dest, source)"));
    assert!(lane.contains("sender.send_selected_host_source(dest, source)"));
    assert!(lane.contains("Self::Resident(_) => Err(source)"));

    let trusted = rust_item(
        &host_op[host_op
            .find("impl HostOpSender")
            .expect("HostOpSender impl")..],
        "pub fn send_selected_host_source(",
    );
    assert!(trusted.contains("directory_generation(&subject)"));
    assert!(trusted.contains("ResidentHostOp::SendSource { dest, source }"));
    assert!(trusted.contains("self.send_recover(wrapped)"));
    assert!(trusted.contains("rejected.into_op()"));
    assert!(trusted.contains("ResidentHostOp::SendSource { source, .. }"));

    let resident = rust_item(
        &host_op[host_op
            .find("impl ResidentHostEffects")
            .expect("ResidentHostEffects impl")..],
        "pub fn send_selected_host_source(",
    );
    assert!(resident.contains("self.send_recover(ResidentHostOp::SendSource { dest, source })"));
    assert!(resident.contains("rejected.into_op()"));
    assert!(resident.contains("ResidentHostOp::SendSource { source, .. }"));

    let ingress = rust_item(&kernel, "fn apply_host_op(&mut self, op: HostOp)");
    assert!(ingress.contains("ResidentHostOp::SendSource { dest, source }"));
    assert!(ingress.contains("accept_selected_rust_host_send_source("));
    let accept = rust_item(
        &kernel,
        "pub(crate) fn accept_selected_rust_host_send_source(",
    );
    assert!(accept.contains("PendingSelectedRustHostSend::unprepared_host(target, source)"));
    assert!(accept.contains("install_selected_send(&subject, generation, pending)"));
}
