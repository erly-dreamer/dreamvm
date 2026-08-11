//! Source guards for BEAM constructor-time admission configuration.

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
fn beam_start_passes_checked_limits_through_the_seed() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-host-runtime/src/embed.rs"));
    let boot = rust_item(&source, "    fn boot(");

    assert!(boot.contains("seed.configure_runtime_limits("));
    assert!(boot.contains("config.process_limit"));
    assert!(boot.contains("config.pending_work_limits"));
    assert!(boot.contains("config.distributed_spawn_cleanup_limit"));
    for forbidden in [
        ".process_table()",
        ".process_table_mut()",
        ".pending_work_defaults()",
        ".set_max_processes(",
        ".set_dist_spawn_cleanup_limit(",
    ] {
        assert!(
            !boot.contains(forbidden),
            "BEAM startup regained raw post-construction configuration: {forbidden}"
        );
    }
}

#[test]
fn scheduler_owns_the_complete_prepublication_install() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let build = rust_item(&source, "    fn build(");

    let pending = build
        .find("PendingWorkDefaultsStore::with_limits(pending_work_limits)")
        .expect("pending-work defaults must be constructed from the checked value");
    let process = build
        .find("ProcessTable::new_with_runtime_limits(")
        .expect("process admission must be configured by construction");
    let cleanup = build
        .find("table.set_dist_spawn_cleanup_limit(distributed_spawn_cleanup_limit)")
        .expect("distributed cleanup must be installed during construction");
    let helper = build
        .find("let runtime_helper_key = table.spawn(")
        .expect("runtime helper publication must remain explicit");

    assert!(pending < process);
    assert!(process < cleanup);
    assert!(cleanup < helper);
}
