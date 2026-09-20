//! Source contract for selected raw positioned I/O.

use std::fs;
use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("crate belongs to the DREAM workspace")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source exists")
}

#[test]
fn selected_inventory_owns_exactly_four_positioned_leaves() {
    let selected = source("crates/dreamvm-bif-file/src/selected.rs");
    for declaration in [
        "name = \"pread\",\n    arity = 3",
        "name = \"pread\",\n    arity = 2",
        "name = \"pwrite\",\n    arity = 3",
        "name = \"pwrite\",\n    arity = 2",
    ] {
        assert!(selected.contains(declaration), "missing {declaration}");
    }
    assert_eq!(
        selected
            .matches("cost = 10,\n    charge_owner = \"continuation\"")
            .count(),
        4
    );
    assert_eq!(selected.matches("cost = 10").count(), 4);
}

#[test]
fn selected_projection_is_bounded_and_host_only_before_admission() {
    let selected = source("crates/dreamvm-bif-file/src/selected.rs");
    let worker = source("crates/dreamvm-bif-file/src/pread_pwrite.rs");
    assert!(selected.contains("const BYTE_SLICE: usize = 64 * 1024"));
    assert!(selected.contains("context.resource_ref(data)?"));
    assert!(selected.contains("selected_handle_from_resource(&reference, owner)"));
    assert!(selected.contains("trap_blocking_resume_future_with("));
    assert!(selected.contains("BlockingSubmitError::Saturated | BlockingSubmitError::Closed"));
    assert!(selected.contains("system_limit"));
    assert!(worker.contains("handle\n        .file_ref()\n        .lock()"));
    assert!(!selected.contains("dreamvm_term::Term"));
    assert!(!selected.contains("OffHeapTerm"));
}

#[test]
fn retry_close_and_exception_terminals_conserve_the_exact_source() {
    let selected = source("crates/dreamvm-bif-file/src/selected.rs");
    let worker = source("crates/dreamvm-bif-file/src/pread_pwrite.rs");
    let handles = source("crates/dreamvm-bif-file/src/handles.rs");
    let trap = source("crates/dreamvm-bif-file/src/trap.rs");
    assert!(selected.contains("token| run_selected_positioned(request, token)"));
    assert!(selected.contains("collector.release_pending(context)?"));
    assert!(worker.contains("if token.is_cancelled()"));
    assert!(handles.contains("PendingCloseGuard"));
    assert!(trap.contains("FileTrapTerminal::RaiseFunctionClause"));
    assert!(trap.contains("context.raise_term(dreamvm_error::Class::Error"));
}

#[test]
fn raw_shims_and_file_intercept_are_default_only() {
    let ops = source("crates/dreamvm-bif-file/src/ops.rs");
    let positioned = source("crates/dreamvm-bif-file/src/pread_pwrite.rs");
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    for symbol in [
        "bif_prim_file_pread_3_shim",
        "bif_prim_file_pread_2_shim",
        "bif_prim_file_pwrite_3_shim",
        "bif_prim_file_pwrite_2_shim",
    ] {
        let index = ops.find(symbol).expect("raw shim remains for default");
        let prefix = &ops[index.saturating_sub(100)..index];
        assert!(prefix.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
    }
    for symbol in ["fn pread3(", "fn pread2(", "fn pwrite3(", "fn pwrite2("] {
        let index = positioned.find(symbol).expect("default entrypoint remains");
        let prefix = &positioned[index.saturating_sub(100)..index];
        assert!(prefix.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
    }
    let marker = "Async file BIFs (pread/pwrite)";
    let index = interp
        .find(marker)
        .expect("default compatibility seam remains");
    assert!(
        interp[index.saturating_sub(120)..index]
            .contains("cfg(not(feature = \"term-heap-kernel-migration\"))")
    );
}
