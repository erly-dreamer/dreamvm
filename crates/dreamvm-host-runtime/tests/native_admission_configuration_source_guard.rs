//! Source guards for native-only constructor-time admission configuration.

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
fn native_start_passes_checked_limits_through_one_constructor() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-host-runtime/src/native_embed.rs"));
    let start = rust_item(&source, "pub fn start_blocking(config: VmConfig)");

    assert!(start.contains("ProcessKernel::with_atom_table_and_runtime_limits("));
    assert!(start.contains("config.process_limit"));
    assert!(start.contains("config.pending_work_limits"));
    for forbidden in [
        ".process_table()",
        ".process_table_mut()",
        ".pending_work_defaults()",
        ".set_max_processes(",
    ] {
        assert!(
            !start.contains(forbidden),
            "native startup regained raw post-construction configuration: {forbidden}"
        );
    }
}

#[test]
fn scheduler_constructor_chain_has_no_post_construction_setter() {
    let root = workspace_root();
    let kernel_source = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let constructor = rust_item(&kernel_source, "pub fn with_atom_table_and_runtime_limits(");
    assert!(constructor.contains("PendingWorkDefaultsStore::with_limits(pending_work_limits)"));
    assert!(constructor.contains("ProcessTable::new_with_runtime_limits("));
    assert!(!constructor.contains(".set("));
    assert!(!constructor.contains("set_max_processes"));

    let table_source = read(root.join("crates/dreamvm-process/src/table.rs"));
    let table_constructor = rust_item(&table_source, "pub fn new_with_runtime_limits(");
    assert!(table_constructor.contains("PidDirectory::new("));
    assert!(table_constructor.contains("process_limit.get()"));
    assert!(table_constructor.contains("with_pid_directory_and_defaults_in_domain("));
    assert!(!table_constructor.contains("set_max_processes"));

    let default_constructor = rust_item(&kernel_source, "pub fn with_atom_table(");
    assert!(default_constructor.contains("ProcessLimit::default()"));
    assert!(default_constructor.contains("PendingWorkLimits::new()"));
    assert!(default_constructor.contains("with_atom_table_and_runtime_limits"));
}

#[test]
fn native_process_kernel_exposes_no_raw_resident_storage() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    for forbidden in ["pub fn process_table(", "pub fn process_table_mut("] {
        assert!(
            !source.contains(forbidden),
            "native ProcessKernel regained raw resident storage: {forbidden}"
        );
    }

    let alias_count = rust_item(
        &source,
        "pub fn channel_alias_count_for_runtime_observation(",
    );
    assert!(alias_count.contains("alias_registry_handle()"));
    assert!(!alias_count.contains("processes"));
    assert!(!alias_count.contains("get("));

    let runtime = read(root.join("crates/dreamvm-host-runtime/src/scheduler_runtime.rs"));
    assert_eq!(
        runtime
            .matches("channel_alias_count_for_runtime_observation()")
            .count(),
        1,
        "the scalar cancellation census must remain the sole runtime caller"
    );

    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    for retained in ["pub fn process_table(", "pub fn process_table_mut("] {
        assert!(
            beam.contains(retained),
            "the separate BEAM Scheduler composition surface disappeared: {retained}"
        );
    }
}
