//! Source laws for retiring the legacy owning-term exception hook from the
//! selected interpreter composition.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_ONLY: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-interp remains below <workspace>/crates")
        .to_path_buf()
}

fn rust_sources_below(root: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root)
        .unwrap_or_else(|error| panic!("failed to list {}: {error}", root.display()))
    {
        let path = entry.expect("read-dir entry").path();
        if path.is_dir() {
            rust_sources_below(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn assert_default_only(source: &str, marker: &str) {
    let position = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing legacy exception hook marker: {marker}"));
    let prefix = &source[position.saturating_sub(192)..position];
    assert!(
        prefix.contains(DEFAULT_ONLY),
        "legacy owning-term exception hook must remain default-only: {marker}",
    );
}

#[test]
fn owning_term_exception_hook_is_default_only_end_to_end() {
    let root = workspace_root();
    let traits = read(root.join("crates/dreamvm-bif-traits/src/lib.rs"));
    let env = read(root.join("crates/dreamvm-bif-traits/src/env.rs"));
    let env_bif = read(root.join("crates/dreamvm-bif-traits/src/env_bif.rs"));
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));

    assert_default_only(&traits, "fn set_exception(&mut self, exc: Exception);");
    assert_default_only(&env, "pub fn set_exception(&mut self, exc: Exception) {");
    assert_eq!(
        env_bif
            .matches("fn set_exception(&mut self, exc: Exception)")
            .count(),
        2,
        "EnvOps retains one declaration and one forwarding implementation",
    );
    for (position, _) in env_bif.match_indices("fn set_exception(&mut self, exc: Exception)") {
        assert!(
            env_bif[position.saturating_sub(192)..position].contains(DEFAULT_ONLY),
            "EnvOps owning-term exception hook must remain default-only",
        );
    }
    assert_default_only(
        &interp,
        "fn set_exception(&mut self, exc: Exception) {\n        ProcessImpl::set_exception(self, exc);",
    );

    for forbidden in [
        "selected BifProcess::set_exception",
        "fn reject_selected_set_exception",
        "SELECTED_SET_EXCEPTION",
    ] {
        assert!(
            !interp.contains(forbidden),
            "selected interpreter retains a fail-closed exception-hook shadow: {forbidden}",
        );
    }
}

#[test]
fn every_bif_process_exception_stub_is_default_only() {
    let root = workspace_root();
    let mut sources = Vec::new();
    rust_sources_below(&root.join("crates"), &mut sources);

    let marker = "fn set_exception(&mut self";
    let mut hook_count = 0usize;
    for path in sources {
        if path.ends_with("selected_legacy_exception_hook_source_guard.rs") {
            continue;
        }
        let source = read(&path);
        for (position, _) in source.match_indices(marker) {
            hook_count += 1;
            assert!(
                source[position.saturating_sub(192)..position].contains(DEFAULT_ONLY),
                "{} retains an owning-term exception hook in the selected composition",
                path.display(),
            );
        }
    }
    assert!(
        hook_count > 0,
        "default composition retains the legacy hook"
    );
}

#[test]
fn default_exception_store_and_slot_entry_drain_remain_covered() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    for marker in [
        "fn set_exception_populates_field()",
        "fn dispatcher_drains_pending_exception_at_slot_entry()",
    ] {
        assert_default_only(&interp, marker);
    }
}
