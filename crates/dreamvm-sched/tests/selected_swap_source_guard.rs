//! Source guards for selected resident register exchange.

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

fn cfg_prefix<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected swap marker: {marker}"));
    &source[start.saturating_sub(256)..start]
}

#[test]
fn selected_swap_prevalidates_and_keeps_words_inside_process_impl() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let exchange = rust_item(&interp, "fn swap_resident_register_words(");

    let admit_left = exchange
        .find("let left_destination = self.reserve_operand_destination(left)?;")
        .expect("swap admits the first destination");
    let admit_right = exchange
        .find("let right_destination = self.reserve_operand_destination(right)?;")
        .expect("swap admits the second destination");
    let copy_left = exchange
        .find("let left_value = read(left);")
        .expect("swap copies the first source after admission");
    let publish_left = exchange
        .find("*self.prepared_operand_destination_slot(left_destination) = right_value;")
        .expect("swap publishes the first exchanged word");
    assert!(admit_left < admit_right);
    assert!(admit_right < copy_left);
    assert!(copy_left < publish_left);

    assert!(
        exchange
            .contains("*self.prepared_operand_destination_slot(right_destination) = left_value;")
    );
    for forbidden in [
        "Term::",
        "ExecutionWord",
        "ProcessTermContext",
        "try_reserve",
        "Vec::",
    ] {
        assert!(
            !exchange.contains(forbidden),
            "selected swap must not broaden resident authority: {forbidden}"
        );
    }
}

#[test]
fn selected_opcode_uses_the_resident_exchange_and_cfg_closes_legacy_swap() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let data = read(root.join("crates/dreamvm-interp/src/dispatch/data.rs"));
    let opcode = rust_item(&interp, "fn op_swap(");

    assert!(opcode.contains("self.process.swap_resident_register_words(*a, *b)?;"));
    assert_eq!(opcode.matches("self.process.ip += 1;").count(), 1);
    assert!(
        cfg_prefix(&data, "pub(crate) fn swap<")
            .contains("not(feature = \"term-heap-kernel-migration\")"),
        "legacy Term swap remains selected-reachable"
    );
}

#[test]
fn real_fixture_forces_a_cross_bank_swap() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-test-fixtures/sources/guards.erl"));
    let probe = source
        .split("swap_probe() ->")
        .nth(1)
        .expect("guards fixture retains swap_probe/0");

    assert!(probe.contains("Pid = self()"));
    assert!(probe.contains("Value = init_yregs_identity(41)"));
    assert!(probe.contains("Swapped = init_yregs_identity(Pid)"));
    assert!(probe.contains("{is_pid(Swapped), Value}."));
}
