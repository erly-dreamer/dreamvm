//! Source guards for selected native-fiber process-monitor admission.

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
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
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

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing monitor admission step: {marker}"))
}

#[test]
fn monitor_probe_describes_only_the_exact_next_signal() {
    let root = workspace_root();
    let inbox = read(root.join("crates/dreamvm-process/src/inbox.rs"));
    let probe = rust_item(
        &inbox,
        "pub fn next_signal_selected_monitor_has_registered_name(",
    );

    assert!(probe.contains("if !self.high_prio.is_empty()"));
    assert!(probe.contains("InboxEntry::Signal(signal) => Some(match &**signal"));
    assert!(probe.contains("Signal::Monitor"));
    assert!(probe.contains("_ => None"));
    assert!(probe.contains(".flatten()"));
    for forbidden in ["next_signal(", "ExecutionWord", "Term", "OwnedTerm"] {
        assert!(
            !probe.contains(forbidden),
            "the immutable scalar probe regained forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn target_storage_is_reserved_before_destructive_signal_take() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let reserve = rust_item(
        &process,
        "pub fn try_reserve_selected_process_monitor_target(",
    );
    for required in [
        "ProcessRareStateBox::try_new",
        "rare.monitors_in.try_reserve(1)?",
        "rare.name_monitors_in.try_reserve(1)?",
    ] {
        assert!(
            reserve.contains(required),
            "missing target reserve law: {required}"
        );
    }
    for forbidden in ["insert(", "ExecutionWord", "Term", "OwnedTerm"] {
        assert!(
            !reserve.contains(forbidden),
            "reservation published monitor semantics or roots: {forbidden}"
        );
    }

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let drain = rust_item(&kernel, "fn drain_native_process_signals_with_service(");
    let probe = position(drain, "next_signal_selected_monitor_has_registered_name()");
    let reservation = position(drain, "try_reserve_selected_process_monitor_target(");
    let take = position(drain, "dreamvm_process::Process::next_signal");
    assert!(probe < reservation && reservation < take);
    assert!(drain[reservation..take].contains("break;"));
}

#[test]
fn origin_reservation_is_scalar_and_nonpublishing() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let reserve = rust_item(
        &process,
        "pub fn try_reserve_selected_process_monitor_origin(",
    );
    assert!(reserve.contains("ProcessRareStateBox::try_new"));
    assert!(reserve.contains("monitors_out\n            .try_reserve(1)"));
    for forbidden in ["insert(", "ExecutionWord", "Term", "OwnedTerm"] {
        assert!(
            !reserve.contains(forbidden),
            "origin reservation published monitor semantics or roots: {forbidden}"
        );
    }
}
