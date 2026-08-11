//! Source-level deletion proof for the Rust-host attachment owner switch.

#[test]
fn rust_hosts_have_one_concrete_store_and_fibers_keep_the_only_gate_map() {
    let kernel = include_str!("../src/process_kernel.rs");
    let store = include_str!("../src/host_attachment.rs");
    let child = include_str!("../src/spawn_child.rs");

    assert!(kernel.contains("host_attachments: HostAttachmentStore"));
    assert!(!kernel.contains("rust_hosts: Vec<"));
    assert!(!kernel.contains("child_drive_gates"));
    assert!(kernel.contains("fiber_drive_gates: HashMap<"));
    assert!(child.contains("RustHost(HostAttachmentKey)"));
    assert!(child.contains("prepare_pending_rust_host"));
    assert!(child.contains("install_pending_rust_host"));
    assert!(!child.contains("install_child_drive_gate"));

    assert!(store.contains("struct HostAttachmentStore"));
    assert!(store.contains("enum HostAttachmentPhase"));
    assert!(store.contains("HostAttachmentPhase::Closing"));
    assert!(!store.contains("trait HostAttachment"));
}
