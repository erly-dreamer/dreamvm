//! Source guards for registered-name consumers of `ProcessServices`.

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

fn assert_service_lookup(label: &str, item: &str) {
    assert!(
        item.contains("process_services()"),
        "{label} must borrow the rooted ProcessServices"
    );
    assert!(
        item.contains("whereis_name"),
        "{label} must retain the registered-name collision check"
    );
    assert!(
        !item.contains("process_table()"),
        "{label} regained raw resident-storage authority"
    );
}

#[test]
fn named_boot_collision_checks_use_process_services() {
    let root = workspace_root();
    let node = read(root.join("crates/dreamvm-node/src/embed.rs"));
    assert_service_lookup("named-node boot", rust_item(&node, "fn build_named_node("));

    let cli = read(root.join("crates/dreamvm-cli/src/daemon_cmd.rs"));
    assert!(!cli.contains("authoritative ProcessTable"));
    assert!(!cli.contains("drained into the `ProcessTable`"));
    for function in [
        "fn install_native_file_server_2(",
        "fn install_native_code_host(",
        "fn install_native_global_host(",
        "fn install_native_net_kernel_host(",
    ] {
        assert_service_lookup(function, rust_item(&cli, function));
    }
}

#[test]
fn scheduler_roots_identity_and_name_services_without_the_table() {
    let root = workspace_root();
    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));

    let services = rust_item(&scheduler, "pub fn process_services(&self)");
    assert!(services.contains("self.kernel.services"));
    assert!(!services.contains("self.kernel.table"));

    let identity = rust_item(&scheduler, "pub fn vm_identity_domain(&self)");
    assert!(identity.contains("self.kernel.services.identity_domain()"));
    assert!(!identity.contains("self.kernel.table"));
}

#[test]
fn boot_driver_uses_services_for_identity_and_user_lookup() {
    let root = workspace_root();
    let boot = read(root.join("crates/dreamvm-sched/src/controllers/boot_executor.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    let snapshot = rust_item(&run_loop, "fn snapshot(");
    assert!(snapshot.contains("services.whereis_name"));
    assert!(!snapshot.contains("ProcessTable"));

    let start = rust_item(&boot, "fn start_boot_driver(");
    assert!(start.contains("local_parts(scheduler.vm_identity_domain())"));
    assert!(!start.contains("process_table()"));
}
