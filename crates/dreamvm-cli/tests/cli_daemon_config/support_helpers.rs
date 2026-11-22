//! Tests for the shared CLI integration-test support module.
//!
//! Keeping these in one integration target avoids running the same support
//! tests once for every test binary that imports `mod support`.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;

use support::{
    assert_result_lines_match, executable_tempfile, normalize_escript_module_names, tempdir,
    tempfile, toolchains_path,
};

fn lines(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn matching_lines_pass() {
    let actual = lines(&["ok|1", "ok|2", "ok|3"]);
    assert_result_lines_match(&actual, &actual.clone(), "", "ctx");
}

#[test]
#[should_panic(expected = "DREAM run truncated -- produced 2 of 5")]
fn shorter_dream_reports_truncation_with_counts() {
    let dream = lines(&["ok|1", "ok|2"]);
    let otp = lines(&["ok|1", "ok|2", "ok|3", "ok|4", "ok|5"]);
    assert_result_lines_match(&dream, &otp, "** exception: timeout", "ctx");
}

#[test]
#[should_panic(expected = "diverged from OTP")]
fn equal_length_divergence_still_fails() {
    let dream = lines(&["ok|1", "ok|9"]);
    let otp = lines(&["ok|1", "ok|2"]);
    assert_result_lines_match(&dream, &otp, "", "ctx");
}

#[test]
fn normalizes_differing_runs_to_the_same_placeholder() {
    let run1 = "{stackdepth_escript__escript__1783__114380__530258__37,level,1,[]}";
    let run2 = "{stackdepth_escript__escript__1783__114448__932199__37,level,1,[]}";
    assert_eq!(
        normalize_escript_module_names(run1),
        normalize_escript_module_names(run2)
    );
    assert_eq!(
        normalize_escript_module_names(run1),
        "{SCRIPT_MODULE,level,1,[]}"
    );
}

#[test]
fn identity_when_no_escript_module_present() {
    let text = "R={custom_eh_called,really_undefined_module_xyz,foo,[1,2]}";
    assert_eq!(normalize_escript_module_names(text), text);
}

#[test]
fn toolchain_path_preserves_root_order() {
    let path = toolchains_path(&[Path::new("/selected/otp"), Path::new("/selected/elixir")]);
    let parts = std::env::split_paths(&path).collect::<Vec<_>>();
    assert_eq!(parts[0], Path::new("/selected/otp/bin"));
    assert_eq!(parts[1], Path::new("/selected/elixir/bin"));
}

#[test]
fn temporary_directories_are_removed_on_drop() {
    let path = {
        let directory = tempdir("support-drop");
        std::fs::write(directory.join("marker"), b"temporary").expect("write marker");
        directory.to_path_buf()
    };

    assert!(!path.exists(), "temporary directory survived owner drop");
}

#[test]
fn temporary_files_preserve_suffix_and_are_removed_on_drop() {
    let path = {
        let file = tempfile("support-file", ".escript", b"main(_) -> ok.\n");
        assert_eq!(
            file.extension().and_then(|value| value.to_str()),
            Some("escript")
        );
        assert_eq!(
            std::fs::read(&file).expect("read tempfile"),
            b"main(_) -> ok.\n"
        );
        file.to_path_buf()
    };

    assert!(!path.exists(), "temporary file survived owner drop");
}

#[cfg(unix)]
#[test]
fn temporary_executables_are_launchable() {
    use std::os::unix::fs::PermissionsExt;

    let file = executable_tempfile("support-executable", ".sh", b"#!/bin/sh\nexit 0\n");
    let mode = std::fs::metadata(&file)
        .expect("stat temporary executable")
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "temporary executable has no execute bit");
    assert!(
        std::process::Command::new(&file)
            .status()
            .expect("launch temporary executable")
            .success(),
        "temporary executable failed"
    );
}
