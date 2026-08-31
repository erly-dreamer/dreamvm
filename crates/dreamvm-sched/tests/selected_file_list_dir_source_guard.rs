//! Source laws for selected `file:list_dir/1` wrapper execution.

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
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_file_list_dir_has_zero_legacy_intercept_authority() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let file_intercept = rust_item(&interp, "fn try_intercept_file(");
    let default_marker = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        \
                          if func_name == \"list_dir\" && arity == 1";
    assert!(
        file_intercept.contains(default_marker),
        "the legacy file:list_dir intercept must be default-only"
    );
    assert_eq!(
        file_intercept
            .matches("if func_name == \"list_dir\" && arity == 1")
            .count(),
        1,
        "file:list_dir must have one cfg-closed legacy intercept"
    );

    let legacy = rust_item(
        &file_intercept[file_intercept.find(default_marker).unwrap()..],
        "if ",
    );
    for required in [
        "process_bif_table.lookup(\"prim_file\", \"list_dir\", 1)",
        "dispatch_process_bif_with_args",
        "InterpError::Exception",
    ] {
        assert!(
            legacy.contains(required),
            "default file:list_dir compatibility branch lost {required}"
        );
    }

    let generic_file_dispatch = rust_item(&interp, "fn dispatch_file_bif_impl<D>(");
    assert!(generic_file_dispatch.contains("(\"list_dir_all\", 1) =>"));
    assert!(
        !generic_file_dispatch.contains("(\"list_dir\", 1) =>"),
        "selected fallthrough must not be reclaimed by the generic file dispatcher"
    );
}

#[test]
fn selected_file_list_dir_falls_through_the_shared_mfa_funnel() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let chain = rust_item(&interp, "fn run_intercept_chain(");
    assert!(chain.contains("self.try_intercept_file("));
    assert!(chain.trim_end().ends_with("None\n    }"));

    let funnel = rust_item(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let intercept = funnel
        .find("self.run_intercept_chain(")
        .expect("shared MFA funnel consults the intercept chain");
    let static_table = funnel[intercept..]
        .find("// --- Static BIF table ---")
        .map(|offset| intercept + offset)
        .expect("intercept fallthrough reaches ordinary MFA resolution");
    let terminal = funnel
        .rfind("FallThrough\n    }")
        .expect("ordinary bytecode and autoload terminal remains live");
    assert!(intercept < static_table && static_table < terminal);
}

#[test]
fn committed_beam_file_host_probe_and_pinned_otp_cover_the_value_shapes() {
    let root = workspace_root();
    let fixture = read(root.join("crates/dreamvm-test-fixtures/sources/file_bif_test.erl"));
    assert!(
        fixture.contains("server_list(Dir) -> gen_server:call(file_server_2, {list_dir, Dir}).")
    );
    assert!(fixture.contains("wrapper_list(Dir) -> file:list_dir(Dir)."));

    let probe = read(root.join("crates/dreamvm/tests/native_file_list_dir_probe.rs"));
    for required in [
        "fixture_bytes(\"file_bif_test\")",
        "install_file_server_2(",
        "\"server_list\"",
        "\"wrapper_list\"",
        "require_pinned_version()",
        "file:list_dir(\\\"listing\\\")",
        "\"missing\"",
        "\"plain.txt\"",
        "\"enoent\"",
        "\"enotdir\"",
    ] {
        assert!(
            probe.contains(required),
            "file list real-BEAM or OTP evidence lost {required}"
        );
    }

    let host = read(root.join("crates/dreamvm-host-runtime/src/file_host.rs"));
    let install = rust_item(&host, "pub fn install_file_server_2(");
    assert!(install.contains("RootRustHostConfig::new"));
    assert!(install.contains("SupervisedFileHost::start("));
    assert!(install.contains("install_file_device_service"));
    let start = rust_item(&host, "pub fn start(");
    assert!(start.contains("HostOp::Register"));
    assert!(start.contains("file_server_2"));
}
