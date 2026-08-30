//! Source guards for selected `init_yregs` ownership and ordering.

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

#[test]
fn selected_init_yregs_uses_the_exact_process_nil_without_allocation() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let opcode = rust_item(&interp, "fn op_init_yregs(");

    let admission = opcode
        .find("let nil = self.process.nil_value();")
        .expect("init_yregs admits the exact process nil before mutation");
    let mutation = opcode
        .find("self.process.y_stack[y_top - 1 - idx] = nil.clone();")
        .expect("init_yregs publishes only the admitted nil word");
    assert!(admission < mutation);
    assert!(opcode.contains("if idx < y_top"));
    assert_eq!(opcode.matches("self.process.ip += 1;").count(), 1);

    for forbidden in ["Term::", "try_reserve", "Vec::", "with_term_ref"] {
        assert!(
            !opcode.contains(forbidden),
            "init_yregs must not use selected-forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn real_fixture_forces_init_yregs_before_a_live_local_call_result() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-test-fixtures/sources/guards.erl"));

    let probe = source
        .split("init_yregs_probe() ->")
        .nth(1)
        .expect("guards fixture retains init_yregs_probe/0");
    assert!(probe.contains("Value = init_yregs_identity(41)"));
    assert!(probe.contains("init_yregs_identity(ok)"));
    assert!(probe.contains("Value."));
}
