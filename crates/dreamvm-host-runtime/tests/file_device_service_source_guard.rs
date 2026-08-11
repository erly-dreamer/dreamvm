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
    assert!(install.contains("install_rust_host(Box::new(host)"));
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
    let context = rust_item(&source, "impl FileDeviceServiceContext<'_>");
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
