//! Source-level guard for the cross-crate process-BIF authority boundary.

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
        .expect("dreamvm-process must remain under <workspace>/crates")
        .to_path_buf()
}

#[test]
fn process_bif_function_pointer_names_only_resident_ops() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/process_bif.rs"));
    assert!(
        source.contains("residents: &mut ResidentOps<'_>"),
        "ProcessBifFn must carry the call-scoped ResidentOps capability"
    );
    assert!(
        !source.contains("ProcessTable"),
        "the process-BIF registration surface must not name raw process storage"
    );
}

#[test]
fn interpreter_context_exposes_resident_ops_not_a_table() {
    let source = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let start = source
        .find("pub struct ProcessBifCtx<'a> {")
        .expect("ProcessBifCtx declaration must exist");
    let body = source[start..]
        .split_once("\n}")
        .expect("ProcessBifCtx declaration must close")
        .0;
    assert!(body.contains("pub resident_ops: ResidentOps<'a>"));
    assert!(!body.contains("pub table:"));
    assert!(!body.contains(": &'a mut ProcessTable"));
    assert!(!body.contains(": &mut ProcessTable"));
    assert!(!source.contains("ProcessBifCtx::process_table_mut"));
    assert!(!source.contains("ctx.table"));
}

#[test]
fn resident_ops_has_no_raw_storage_escape_surface() {
    let source = read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resident_ops.rs"));
    for forbidden in [
        "impl Deref for ResidentOps",
        "impl DerefMut for ResidentOps",
        "pub fn table(",
        "pub fn process_table(",
        "pub fn process_table_mut(",
        "pub fn get(",
        "pub fn get_mut(",
        "pub fn timers_mut(",
        "pub fn pending_spawns_mut(",
        "pub fn iter(",
        "pub fn run_queue(",
        "pub fn home_directory(",
        "pub fn route_directory(",
    ] {
        assert!(
            !source.contains(forbidden),
            "ResidentOps must not expose forbidden raw authority: {forbidden}"
        );
    }
}
