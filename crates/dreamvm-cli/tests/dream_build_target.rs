//! `dreamvm build` hands Cargo the target that selected the manifest's
//! overlays, whichever setting named it, and ignores runtime-only settings.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;

/// A `cargo` wrapper that logs each invocation's arguments and stops the
/// build at `cargo build`, passing everything else to the real Cargo.
fn cargo_wrapper(dir: &Path, log: &Path) {
    let real = Command::new("sh")
        .args(["-c", "command -v cargo"])
        .output()
        .expect("locate cargo");
    let real = String::from_utf8(real.stdout).expect("cargo path");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
         if [ \"$1\" = build ]; then exit 1; fi\nexec '{}' \"$@\"\n",
        log.display(),
        real.trim()
    );
    let wrapper = dir.join("cargo");
    std::fs::write(&wrapper, script).expect("write wrapper");
    std::process::Command::new("chmod")
        .args(["+x"])
        .arg(&wrapper)
        .status()
        .expect("chmod wrapper");
}

#[test]
fn build_passes_the_configured_target_to_cargo() {
    let tmp = support::tempdir("build-target");
    let project = tmp.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nruntime = \"none\"\n[build]\ntarget = \"aarch64-unknown-linux-gnu\"\n",
    )
    .unwrap();
    let bin = tmp.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = tmp.join("cargo.log");
    cargo_wrapper(&bin, &log);
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();

    for (target_env, expected) in [
        (None, "aarch64-unknown-linux-gnu"),
        (
            Some("x86_64-unknown-linux-musl"),
            "x86_64-unknown-linux-musl",
        ),
    ] {
        let _ = std::fs::remove_file(&log);
        let mut build = Command::new(support::dream_bin());
        build
            .arg("build")
            .arg("--scratch-dir")
            .arg(tmp.join("scratch"))
            .current_dir(&project)
            .env("PATH", &path)
            .env("DREAMVM_SCHEDULERS", "0")
            .env_remove("DREAMVM_TARGET")
            .stdin(std::process::Stdio::null());
        if let Some(target) = target_env {
            build.env("DREAMVM_TARGET", target);
        }
        let out = output_bounded(&mut build, Duration::from_secs(60));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "the wrapper stops the build: {stderr}"
        );
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let build_call = calls
            .lines()
            .find(|line| line.starts_with("build "))
            .unwrap_or_else(|| panic!("no `cargo build` call: {calls}\n{stderr}"));
        assert!(
            build_call.contains(&format!("--target {expected} ")),
            "{target_env:?}: {build_call}"
        );
    }
}

/// Build failures name the selected `[rust] build_tool` driver, not Cargo.
#[test]
fn build_failures_name_the_selected_build_driver() {
    let tmp = support::tempdir("build-driver");
    // The generated runtime crate is what `[rust] build_tool` builds.
    let project = tmp.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("dreamvm.toml"),
        "[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n\
         [rust]\nbuild_tool = \"cross\"\n",
    )
    .unwrap();
    // A `cross` stub that reports no artifact and exits with `$CROSS_STUB_EXIT`.
    let bin = tmp.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("cross");
    std::fs::write(&stub, "#!/bin/sh\nexit \"$CROSS_STUB_EXIT\"\n").expect("write stub");
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&stub)
        .status()
        .expect("chmod stub");
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();

    for (exit, expected) in [
        ("42", "`cross build --target "),
        (
            "0",
            "`cross build` completed without reporting the generated dreamvm executable",
        ),
    ] {
        let mut build = Command::new(support::dream_bin());
        build
            .arg("build")
            .arg("--scratch-dir")
            .arg(tmp.join("scratch"))
            .current_dir(&project)
            .env("PATH", &path)
            .env("CROSS_STUB_EXIT", exit)
            .env("DREAMVM_SCHEDULERS", "0")
            .env_remove("DREAMVM_TARGET")
            .stdin(std::process::Stdio::null());
        let out = output_bounded(&mut build, Duration::from_secs(60));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "exit {exit}: the stub stops the build"
        );
        assert!(stderr.contains(expected), "exit {exit}: {stderr}");
        if exit == "42" {
            assert!(stderr.contains("failed with exit status: 42"), "{stderr}");
        }
    }
}
