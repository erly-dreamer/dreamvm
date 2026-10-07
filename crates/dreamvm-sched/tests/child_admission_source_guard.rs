//! Source-level guards for the exact child-admission capability boundary.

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

fn declaration<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let source = source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing declaration start: {start}"))
        .1;
    source
        .split_once(end)
        .unwrap_or_else(|| panic!("missing declaration end after {start}: {end}"))
        .0
}

#[test]
fn builder_and_pending_receipt_expose_no_runtime_authority() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/spawn_child.rs"));
    let builder = declaration(&source, "pub type ChildBuilder =", ">;");
    for forbidden in [
        "ProcessServices",
        "ProcessTable",
        "Scheduler",
        "HostOpSender",
        "SubstrateQuery",
    ] {
        assert!(
            !builder.contains(forbidden),
            "ChildBuilder must not receive pre-accept authority: {forbidden}"
        );
    }
    assert!(builder.contains("ResidentRuntimeReceiver"));
    assert!(!builder.contains("Arc<ResidentRuntime>"));

    let admission = declaration(
        &source,
        "impl<'a> ChildAdmission<'a> {",
        "impl Drop for ChildAdmission<'_>",
    );
    for forbidden in [
        "pub fn child_sender(",
        "pub fn host_op_sender(",
        "pub fn process_services(",
        "pub fn substrate_query_sender(",
        "pub fn pid_generator(",
        "pub fn runtime(",
        "pub fn install_rust_attachment(",
    ] {
        assert!(
            !admission.contains(forbidden),
            "ChildAdmission must not expose pre-accept authority: {forbidden}"
        );
    }

    let pending = declaration(
        &source,
        "impl ChildReceipt {",
        "impl std::fmt::Debug for ChildReceipt",
    );
    for forbidden in [
        "pub fn runtime(",
        "pub fn resident_effects(",
        "pub fn child_spawner(",
        "pub fn query_handle(",
        "pub fn pid_generator(",
        "pub fn atom_table(",
        "pub fn resource_owner(",
    ] {
        assert!(
            !pending.contains(forbidden),
            "Pending ChildReceipt must remain lifecycle-only: {forbidden}"
        );
    }
}

#[test]
fn fiber_startup_uses_one_exact_cold_park() {
    let root = workspace_root();
    let process_tier = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    assert!(process_tier.contains("fiber.park_startup_terminal()"));
    assert!(
        !process_tier.contains("sleep(Duration::ZERO)"),
        "startup completion must not poll through the timer path"
    );

    let channel = read(root.join("crates/dreamvm-fiber/src/channel.rs"));
    assert!(channel.contains("StartupTerminal"));
    assert!(channel.contains("StartupReleased"));

    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    assert!(process.contains("StartupWaiting"));
    assert!(process.contains("StartupReleased"));

    let scheduler = read(root.join("crates/dreamvm-sched/src/spawn_child.rs"));
    assert!(scheduler.contains("ReleaseStartupWait"));
    assert!(scheduler.contains("cleanup.generation"));
}
