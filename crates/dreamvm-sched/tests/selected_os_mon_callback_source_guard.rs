//! Source laws for selected `os_mon` callback dispatch.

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

fn cfg_item<'source>(source: &'source str, cfg: &str, marker: &str) -> &'source str {
    let cfg_start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    rust_item(&source[cfg_start..], marker)
}

#[test]
fn selected_os_mon_intercept_only_refreshes_configuration() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let selected = cfg_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn try_intercept_os_mon(",
        "fn try_intercept_os_mon(",
    );
    let default = cfg_item(
        &interp,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn try_intercept_os_mon(",
        "fn try_intercept_os_mon(",
    );

    assert!(selected.contains("self.refresh_os_mon_config(true)"));
    assert!(selected.trim_end().ends_with("None\n    }"));
    assert!(default.contains("self.dispatch_bif(bif_ref, &args)"));
    assert!(default.contains("NativeOutcome::Except(exc)"));

    for forbidden in [
        "Vec<Term>",
        "ExecutionWord",
        "self.process.x_regs",
        "self.dispatch_bif(",
        "NativeOutcome",
        "InterpError::Exception",
        ".view()",
    ] {
        assert!(
            !selected.contains(forbidden),
            "selected os_mon intercept retains old authority: {forbidden}"
        );
    }
}

#[test]
fn selected_os_mon_falls_through_to_resident_stateless_dispatch() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let selected_dispatch = cfg_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    #[allow(clippy::too_many_arguments)]\n    fn dispatch_static_bif_call(",
        "fn dispatch_static_bif_call(",
    );
    assert!(selected_dispatch.contains("prepare_resident_stateless_bif_x_prefix("));
    assert!(selected_dispatch.contains("finish_resident_stateless_bif_replay()"));

    for marker in [
        "fn prepare_resident_stateless_bif_x_prefix(",
        "fn finish_resident_stateless_bif_replay(",
    ] {
        let item = rust_item(&interp, marker);
        for forbidden in [
            "Vec<Term>",
            "ExecutionWord",
            "InterpError::Exception",
            ".view()",
        ] {
            assert!(
                !item.contains(forbidden),
                "selected os_mon resident call graph item {marker} retains {forbidden}"
            );
        }
    }

    let chain = rust_item(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let intercept = chain
        .find("self.run_intercept_chain(")
        .expect("resolved MFA dispatch consults interpreter intercepts");
    let static_bif = chain[intercept..]
        .find("self.dispatch_static_bif_call(")
        .map(|offset| intercept + offset)
        .expect("resolved MFA dispatch reaches static BIFs after intercept fallthrough");
    assert!(intercept < static_bif);
}

#[test]
fn real_beam_and_pinned_otp_cover_os_mon_callbacks() {
    let root = workspace_root();
    let callback = read(root.join("crates/dreamvm/tests/os_mon_callback_probe.rs"));
    assert!(
        callback.contains("fn os_mon_app_starts_and_livedashboard_callback_returns_real_data()")
    );
    assert!(callback.contains("fixture_bytes(\"os_mon_callback_probe\")"));

    let differential = read(root.join("crates/dreamvm/tests/bounded_io_parity_diff.rs"));
    assert!(differential.contains("fn bounded_io_and_system_edges_match_pinned_otp()"));
    assert!(differential.contains("OtpInstallation::discover()"));
    assert!(differential.contains("fixture_bytes(\"bounded_io_parity\")"));

    let fixture = read(root.join("crates/dreamvm-test-fixtures/sources/bounded_io_parity.erl"));
    assert!(fixture.contains("capture(fun() -> os_mon:init(not_a_list) end)"));
}
