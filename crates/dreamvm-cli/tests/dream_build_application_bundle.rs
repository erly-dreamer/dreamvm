//! A generated DREAM executable carries every application the build manifest
//! names.
//!
//! This test deliberately runs the published binary from an otherwise empty
//! directory. The manifest explicitly lists both fixture applications:
//! application A calls application B, and both verify their `.app`
//! metadata and `priv` resources from the executable.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use support::{dream_bin, tempdir};

fn fixture_root(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/application_bundle")
        .join(name)
}

#[test]
#[ignore = "assembles a release executable; run in the strict acceptance lane"]
fn assembled_binary_runs_bundled_application_without_loose_files() {
    let project = tempdir("application-bundle-build");
    let manifest = project.join("dreamvm.toml");
    let output = project.join("dist/dreamvm");
    std::fs::write(
        &manifest,
        format!(
            "[project]\nruntime = \"otp\"\n\n[[project.applications]]\nname = \"bundle_probe\"\nversion = \"1.0.0\"\npath = {:?}\n\n[[project.applications]]\nname = \"dependency_probe\"\nversion = \"2.0.0\"\npath = {:?}\n\n[build]\nsnapshot = false\n",
            fixture_root("bundle_probe-1.0.0").display().to_string(),
            fixture_root("dependency_probe-2.0.0").display().to_string()
        ),
    )
    .expect("write build manifest");

    let mut build = assert_cmd::Command::new(dream_bin());
    build
        .args(["build", "--manifest"])
        .arg(&manifest)
        .args(["--output"])
        .arg(&output)
        .timeout(Duration::from_secs(1800));
    let built = build.output().expect("run dreamvm build");
    assert!(
        built.status.success(),
        "dreamvm build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );

    let clean = tempdir("application-bundle-runtime");
    let binary = clean.join("dreamvm");
    // The user's cache is not beside the binary: the embedded OTP's `inet_gethost`
    // port program is written there, as a derived file a boot can recreate.
    let home = tempdir("application-bundle-home");
    let cache = home.join("cache");
    std::fs::copy(&output, &binary).expect("copy only assembled binary");

    let mut runtime = assert_cmd::Command::new(&binary);
    runtime
        .args([
            "erl",
            "-noshell",
            "-eval",
            "Info = dreamvm:build_info(), [AppA, AppB] = maps:get(applications, Info), io:format(\"PROFILE=~s~n\", [maps:get(runtime_profile, Info)]), io:format(\"BUNDLE_SHA=~s~n\", [maps:get(application_bundle_sha256, Info)]), io:format(\"APPS=~s:~s:~s,~s:~s:~s~n\", [maps:get(name, AppA), maps:get(version, AppA), binary_to_list(maps:get(sha256, AppA)), maps:get(name, AppB), maps:get(version, AppB), binary_to_list(maps:get(sha256, AppB))]), case catch bundle_probe:probe() of {'EXIT', Reason} -> io:format(\"PROBE_ERROR=~p~n\", [Reason]), halt(1); Result -> io:format(\"RESULT=~p~n\", [Result]), halt(0) end.",
        ])
        .current_dir(&clean)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_EMBED_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env_remove("DREAMVM_EMBED_ELIXIR_ROOT")
        .env("ERL_LIBS", "")
        .env("PATH", &clean)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &cache)
        .timeout(Duration::from_secs(120));
    let runtime = runtime.output().expect("run copied executable");

    assert!(
        runtime.status.success(),
        "copied executable failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&runtime.stdout),
        String::from_utf8_lossy(&runtime.stderr)
    );
    assert!(
        String::from_utf8_lossy(&runtime.stdout)
            .lines()
            .any(|line| line.trim() == "RESULT={bundle_probe,dependency_probe}"),
        "fixtures did not complete both bundled metadata/resource probes"
    );
    let stdout = String::from_utf8_lossy(&runtime.stdout);
    assert!(stdout.lines().any(|line| line == "PROFILE=otp"));
    let digest = stdout
        .lines()
        .find_map(|line| line.strip_prefix("BUNDLE_SHA="))
        .expect("generated build info must report the aggregate bundle digest");
    assert_eq!(digest.len(), 64, "bundle digest must be SHA-256 hex");
    assert!(
        digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "bundle digest must be lowercase hex: {digest}"
    );
    let apps_line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("APPS="))
        .expect("build info must report per-application provenance");
    let entries: Vec<Vec<&str>> = apps_line
        .split(',')
        .map(|entry| entry.split(':').collect())
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "exactly two provenance entries: {apps_line}"
    );
    let expected_apps = [("bundle_probe", "1.0.0"), ("dependency_probe", "2.0.0")];
    let mut digests = Vec::new();
    for (entry, (name, version)) in entries.iter().zip(expected_apps) {
        assert_eq!(entry.first(), Some(&name), "application order: {apps_line}");
        assert_eq!(
            entry.get(1),
            Some(&version),
            "application version: {apps_line}"
        );
        let digest = entry.get(2).copied().unwrap_or("");
        assert_eq!(
            digest.len(),
            64,
            "{name} digest must be SHA-256 hex: {apps_line}"
        );
        assert!(
            digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{name} digest must be lowercase hex: {apps_line}"
        );
        digests.push(digest);
    }
    assert_ne!(
        digests[0], digests[1],
        "distinct applications must carry distinct digests: {apps_line}"
    );
    assert_eq!(
        std::fs::read_dir(&clean)
            .expect("read clean runtime directory")
            .count(),
        1,
        "runtime directory must contain only the copied executable"
    );
    support::assert_cached_bindir(&home, &cache);

    let doctor = Command::new(&binary)
        .args(["doctor", "--epmd-address", "127.0.0.1:0"])
        .current_dir(&clean)
        .env_clear()
        .env("PATH", &clean)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &cache)
        .output()
        .expect("inspect copied assembled executable");
    let doctor_stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        doctor.status.success(),
        "assembled doctor failed:\nstdout:\n{doctor_stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(
        doctor_stdout.contains("PASS  runtime profile: otp; validated embedded OTP archive")
            && doctor_stdout.contains("PASS  build provenance: assembled executable")
            && doctor_stdout.contains("2 application(s)"),
        "doctor did not recognize its assembled bundle:\n{doctor_stdout}"
    );

    // argv[0] dispatch must preserve the same composition-root bundle when the
    // executable is exposed under OTP's `erl` basename.
    let erl = clean.join("erl");
    std::os::unix::fs::symlink(&binary, &erl).expect("create erl compatibility link");
    let basename_runtime = Command::new(&erl)
        .args([
            "-noshell",
            "-eval",
            &support::wrap_eval_diagnostics(
                "io:format(\"BASENAME=~p~n\", [bundle_probe:ping()]), halt(0).",
            ),
        ])
        .current_dir(&clean)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_EMBED_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env_remove("DREAMVM_EMBED_ELIXIR_ROOT")
        .env("ERL_LIBS", "")
        .env("PATH", &clean)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &cache)
        .output()
        .expect("run copied executable through erl basename");
    assert!(
        basename_runtime.status.success()
            && String::from_utf8_lossy(&basename_runtime.stdout).contains("BASENAME=pong"),
        "erl basename lost the application bundle:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&basename_runtime.stdout),
        String::from_utf8_lossy(&basename_runtime.stderr)
    );

    // `peer` re-executes this generated binary with `-user peer` and no clap
    // subcommand. Its child must receive the same bundle handle too.
    let peer_eval = "case peer:start(#{connection => standard_io, wait_boot => 15000}) of \
         {ok, Peer, _Node} -> Result = peer:call(Peer, bundle_probe, ping, []), \
         io:format(\"PEER_BUNDLE=~p~n\", [Result]), peer:stop(Peer), halt(0); \
         Other -> io:format(\"PEER_FAIL=~p~n\", [Other]), halt(1) end.";
    let mut peer_runtime = assert_cmd::Command::new(&binary);
    peer_runtime
        .args(["erl", "-noshell", "-eval", peer_eval])
        .current_dir(&clean)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_EMBED_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT")
        .env_remove("DREAMVM_EMBED_ELIXIR_ROOT")
        .env("ERL_LIBS", "")
        .env("PATH", &clean)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &cache)
        .timeout(Duration::from_secs(120));
    let peer_output = peer_runtime.output().expect("run bundled peer child");
    assert!(
        peer_output.status.success()
            && String::from_utf8_lossy(&peer_output.stdout).contains("PEER_BUNDLE=pong"),
        "peer child lost the application bundle:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&peer_output.stdout),
        String::from_utf8_lossy(&peer_output.stderr)
    );
}
