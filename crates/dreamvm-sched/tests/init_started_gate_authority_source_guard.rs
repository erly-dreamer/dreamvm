//! Source guards for scheduler-owned interactive init completion.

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

#[test]
fn cli_uses_only_scheduler_init_completion_operations() {
    let root = workspace_root();
    let cli = read(root.join("crates/dreamvm-cli/src/daemon_cmd.rs"));

    assert_eq!(
        cli.matches("arm_interactive_init_started_gate()").count(),
        1
    );
    assert_eq!(
        cli.matches("complete_interactive_init_started_gate()")
            .count(),
        1
    );
    for forbidden in [
        ".init_started_gate()",
        "let init_started_gate",
        "fn release_init_started_gate(",
        "dreamvm_interp::InitStartedGate",
        ".mark_started()",
    ] {
        assert!(
            !cli.contains(forbidden),
            "CLI regained split init-completion authority: {forbidden}"
        );
    }
}

#[test]
fn scheduler_owns_gate_linearization_and_resident_delivery() {
    let root = workspace_root();
    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    assert!(!scheduler.contains("pub fn init_started_gate(&self)"));

    let arm = rust_item(
        &scheduler,
        "pub fn arm_interactive_init_started_gate(&self)",
    );
    assert!(arm.contains("self.env.init_started_gate.arm()"));
    assert!(!arm.contains("Arc::clone"));

    let complete = rust_item(
        &scheduler,
        "pub fn complete_interactive_init_started_gate(&mut self)",
    );
    for required in [
        "self.env.init_started_gate.mark_started()",
        "ResidentOps::bind(&mut self.kernel.table, None)",
        "residents.resident_pid(&pid)",
        "residents.deliver_send(&pid, &target, &message(), true)",
        "Term::tuple",
        "b\"init\"",
        "b\"started\"",
    ] {
        assert!(
            complete.contains(required),
            "scheduler completion lost required semantic: {required}"
        );
    }
    assert!(!complete.contains("process_table()"));
    assert!(!complete.contains("process_table_mut()"));

    let mark = complete.find("mark_started()").unwrap();
    let bind = complete.find("ResidentOps::bind").unwrap();
    let validate = complete.find("residents.resident_pid").unwrap();
    let deliver = complete.find("residents.deliver_send").unwrap();
    assert!(mark < bind && bind < validate && validate < deliver);
}
