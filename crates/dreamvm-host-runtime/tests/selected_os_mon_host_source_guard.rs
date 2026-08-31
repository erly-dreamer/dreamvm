//! Source laws for the selected `os_mon` host boundary.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-host-runtime remains below <workspace>/crates")
        .to_path_buf()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn rust_sources_below(root: &Path) -> Vec<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    let mut sources = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", directory.display()))
        {
            let path = entry.expect("source directory entry is readable").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(path);
            }
        }
    }
    sources.sort();
    sources
}

#[test]
fn selected_composition_cannot_compile_or_register_raw_os_mon_hosts() {
    let root = workspace_root();
    let host_src = root.join("crates/dreamvm-host-runtime/src");
    let lib = read(host_src.join("lib.rs"));
    assert!(lib.contains(
        "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]\n\
         mod os_mon_host;"
    ));

    let os_mon_path = host_src.join("os_mon_host.rs");
    let os_mon = read(&os_mon_path);
    for native_type in [
        "dreamvm_os_mon_cpu_sup",
        "dreamvm_os_mon_memsup",
        "dreamvm_os_mon_disksup",
    ] {
        assert_eq!(
            os_mon.matches(native_type).count(),
            1,
            "default os_mon host registers {native_type} exactly once"
        );
    }

    for path in rust_sources_below(&host_src) {
        if path == os_mon_path {
            continue;
        }
        let source = read(&path);
        for forbidden in [
            "dreamvm_os_mon_cpu_sup",
            "dreamvm_os_mon_memsup",
            "dreamvm_os_mon_disksup",
            "register_native_gen_server!(dreamvm_os_mon_",
        ] {
            assert!(
                !source.contains(forbidden),
                "{} retains a selected-reachable os_mon host registration: {forbidden}",
                path.display()
            );
        }
    }
}

#[test]
fn default_os_mon_callbacks_keep_real_beam_and_pinned_otp_evidence() {
    let root = workspace_root();
    let callback = read(root.join("crates/dreamvm/tests/os_mon_callback_probe.rs"));
    assert!(
        callback.contains("fn os_mon_app_starts_and_livedashboard_callback_returns_real_data()")
    );
    assert!(callback.contains("fixture_bytes(\"os_mon_callback_probe\")"));

    let differential =
        read(root.join("crates/dreamvm-cli/tests/dream_observer_backend_osmon_diff.rs"));
    assert!(differential.contains("fn dream_os_mon_application_and_apis_match_otp()"));
    assert!(differential.contains("fn mise_otp_root() -> Option<PathBuf>"));
    assert!(differential.contains("fn otp_escript(otp_root: &Path) -> PathBuf"));
    assert!(differential.contains("application:ensure_all_started(os_mon)"));
}
