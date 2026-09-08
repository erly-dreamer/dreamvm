//! Source laws for the selected boot executor's owned terminal boundary.

use std::fs;
use std::path::{Path, PathBuf};

use dreamvm_sched::BootExecError;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn cfg_item<'source>(source: &'source str, cfg: &str, marker: &str) -> &'source str {
    let cfg_start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    rust_item(&source[cfg_start..], marker)
}

#[test]
fn selected_seed_uses_the_term_domain_facade_and_owned_table_transaction() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let selected = cfg_item(
        &boot,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn seed_prim_loader_config(",
        "fn seed_prim_loader_config(",
    );
    for required in [
        ".build_prim_loader_persistent_term_seed(&key, &efile, &undefined)",
        "let (key, value) = seed.into_parts()",
        ".persistent_term_table()",
        ".put(key, value)",
        "failure.into_parts()",
        "BootExecError::PrimLoaderConfigUnavailable",
    ] {
        assert!(selected.contains(required), "selected seed lost {required}");
    }
    for forbidden in ["Term::tuple", "OwnedTerm::from_raw", ".borrow()"] {
        assert!(
            !selected.contains(forbidden),
            "selected seed regained legacy construction: {forbidden}"
        );
    }

    let legacy = cfg_item(
        &boot,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn seed_prim_loader_config(",
        "fn seed_prim_loader_config(",
    );
    assert!(legacy.contains("Term::tuple"));
}

#[test]
fn selected_terminal_decodes_owned_results_without_raw_term_projection() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let drive = rust_item(&boot, "fn drive_until_exit(");
    assert!(drive.contains("crate::SchedulerExitReason::Normal"));
    assert!(drive.contains("crate::SchedulerExitReason::Abnormal"));
    assert!(drive.contains("InterpError::OwnedUncaughtException"));
    assert!(drive.contains("exc.reason().clone()"));

    let decode = cfg_item(
        &boot,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn boot_failed_to_error(",
        "fn boot_failed_to_error(",
    );
    assert!(decode.contains("unpack_owned_boot_failed"));
    assert!(decode.contains("reason: reason.clone()"));
    assert!(!decode.contains("OwnedTerm::from_raw"));

    let role = rust_item(&boot, "fn owned_tuple_role(");
    assert!(role.contains("OwnedTermRolePath::root()"));
    assert!(role.contains(".tuple_field(index)"));
    assert!(role.contains("select_same_backing_roles"));
}

#[test]
fn selected_seed_failure_has_a_typed_boot_diagnostic() {
    let error = BootExecError::PrimLoaderConfigUnavailable {
        reason: "allocation refused".to_string(),
    };
    assert_eq!(
        error.to_string(),
        "boot script: erl_prim_loader persistent config is unavailable: allocation refused"
    );
}
