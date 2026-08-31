//! Source laws for selected `file:consult/1` wrapper execution.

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
fn selected_file_consult_has_zero_legacy_parser_authority() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let default_cfg = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    for item in [
        "enum EmbeddedConsultBytes",
        "fn dispatch_file_consult<P: SchedulingPolicy>",
        "fn shape_file_consult_result",
    ] {
        let position = interp
            .find(item)
            .unwrap_or_else(|| panic!("missing {item}"));
        let prefix = &interp[..position];
        assert_eq!(
            prefix.lines().map(str::trim).rfind(|line| !line.is_empty()),
            Some(default_cfg),
            "legacy consult item must be default-only: {item}"
        );
    }

    let file_intercept = rust_item(&interp, "fn try_intercept_file(");
    let branch = "if func_name == \"consult\" && arity == 1";
    assert_eq!(
        file_intercept.matches(branch).count(),
        1,
        "the legacy consult branch must remain unique"
    );
    let branch_position = file_intercept.find(branch).expect("consult branch");
    assert_eq!(
        file_intercept[..branch_position]
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty()),
        Some(default_cfg),
        "the legacy direct parser must be unreachable in selected execution"
    );

    let generic = rust_item(&interp, "fn dispatch_file_bif_impl<D>(");
    assert!(
        !generic.contains("(\"consult\", 1)"),
        "generic direct dispatch must not reclaim selected file:consult"
    );
}

#[test]
fn selected_file_consult_falls_through_after_embedded_open_projection() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let chain = rust_item(&interp, "fn run_intercept_chain(");
    let embedded = chain
        .find("self.try_intercept_embedded_file(")
        .expect("embedded path intercept remains live");
    let file = chain
        .find("self.try_intercept_file(")
        .expect("file intercept remains in the shared funnel");
    assert!(
        embedded < file,
        "embedded opens must project before file fallthrough"
    );
    assert!(chain.trim_end().ends_with("None\n    }"));

    let embedded_file = rust_item(&interp, "fn try_intercept_embedded_file(");
    for required in [
        "let is_open = func_name == \"open\" && arity == 2",
        "cp.materialize_embedded_file(virtual_path)",
        "self.process.x_regs[0] = charlist_from_str",
        "None",
    ] {
        assert!(
            embedded_file.contains(required),
            "embedded consult-open projection lost {required}"
        );
    }

    let funnel = rust_item(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let intercept = funnel
        .find("self.run_intercept_chain(")
        .expect("shared MFA funnel consults the intercept chain");
    let terminal = funnel
        .rfind("FallThrough\n    }")
        .expect("ordinary bytecode and autoload terminal remains live");
    assert!(intercept < terminal);
}

#[test]
fn committed_beam_file_device_and_pinned_otp_cover_consult_shapes() {
    let root = workspace_root();
    let fixture = read(root.join("crates/dreamvm-test-fixtures/sources/file_bif_test.erl"));
    for required in [
        "wrapper_consult(Path) -> file:consult(Path).",
        "server_consult(Path)",
        "file:open(Path, [read])",
        "epp:set_encoding(Fd)",
        "io:read(Fd, '', Line)",
        "file:close(Fd)",
    ] {
        assert!(
            fixture.contains(required),
            "consult fixture lost {required}"
        );
    }

    let probe = read(root.join("crates/dreamvm/tests/native_file_consult_probe.rs"));
    for required in [
        "fixture_bytes(\"file_bif_test\")",
        "install_file_server_2(",
        "\"server_consult\"",
        "\"wrapper_consult\"",
        "require_pinned_version()",
        "file:consult(\\\"terms.consult\\\")",
        "file:consult(\\\"missing.consult\\\")",
        "{error,enoent}",
    ] {
        assert!(
            probe.contains(required),
            "file consult real-BEAM or OTP evidence lost {required}"
        );
    }

    let device_probe = read(root.join("crates/dreamvm/tests/native_consult_get_until_probe.rs"));
    for required in [
        "io_lib:get_until",
        "erl_scan:tokens",
        "request_apply",
        "install_file_server_2(",
    ] {
        assert!(
            device_probe.contains(required),
            "existing get_until terminal proof lost {required}"
        );
    }
}
