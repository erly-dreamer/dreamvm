//! A generated DREAM executable carries an OTP application's code and data.
//!
//! This test deliberately runs the published binary from an otherwise empty
//! directory. The fixture module loads its own `.app` metadata, resolves its
//! `priv` directory, and reads a resource before returning `pong`.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use support::{dream_bin, tempdir};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/application_bundle/bundle_probe-1.0.0")
}

#[test]
#[ignore = "assembles a release executable; run in the strict acceptance lane"]
fn assembled_binary_runs_bundled_application_without_loose_files() {
    let project = tempdir("application-bundle-build");
    let manifest = project.join("dream.build.toml");
    let output = project.join("dist/dreamvm");
    std::fs::write(
        &manifest,
        format!(
            "[runtime]\nprofile = \"otp\"\n\n[application]\nname = \"bundle_probe\"\nversion = \"1.0.0\"\npath = {:?}\n",
            fixture_root().display().to_string()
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
    std::fs::copy(&output, &binary).expect("copy only assembled binary");

    let runtime = Command::new(&binary)
        .args([
            "erl",
            "-noshell",
            "-eval",
            "Info = dreamvm:build_info(), io:format(\"PROFILE=~s~n\", [maps:get(runtime_profile, Info)]), io:format(\"APP_SHA=~s~n\", [maps:get(application_sha256, Info)]), io:format(\"~p~n\", [bundle_probe:probe()]), halt(0).",
        ])
        .current_dir(&clean)
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_EMBED_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT")
        .env_remove("DREAM_EMBED_ELIXIR_ROOT")
        .env("ERL_LIBS", "")
        .env("PATH", &clean)
        .output()
        .expect("run copied executable");

    assert!(
        runtime.status.success(),
        "copied executable failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&runtime.stdout),
        String::from_utf8_lossy(&runtime.stderr)
    );
    assert!(
        String::from_utf8_lossy(&runtime.stdout)
            .lines()
            .any(|line| line.trim() == "pong"),
        "fixture did not complete its bundled metadata/resource probe"
    );
    let stdout = String::from_utf8_lossy(&runtime.stdout);
    assert!(stdout.lines().any(|line| line == "PROFILE=otp"));
    let digest = stdout
        .lines()
        .find_map(|line| line.strip_prefix("APP_SHA="))
        .expect("generated build info must report the application archive digest");
    assert_eq!(digest.len(), 64, "application digest must be SHA-256 hex");
    assert!(
        digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "application digest must be lowercase hex: {digest}"
    );
    assert_eq!(
        std::fs::read_dir(&clean)
            .expect("read clean runtime directory")
            .count(),
        1,
        "runtime directory must contain only the copied executable"
    );

    // argv[0] dispatch must preserve the same composition-root bundle when the
    // executable is exposed under OTP's `erl` basename.
    let erl = clean.join("erl");
    std::os::unix::fs::symlink(&binary, &erl).expect("create erl compatibility link");
    let basename_runtime = Command::new(&erl)
        .args([
            "-noshell",
            "-eval",
            "io:format(\"BASENAME=~p~n\", [bundle_probe:ping()]), halt(0).",
        ])
        .current_dir(&clean)
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_EMBED_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT")
        .env_remove("DREAM_EMBED_ELIXIR_ROOT")
        .env("ERL_LIBS", "")
        .env("PATH", &clean)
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
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_EMBED_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT")
        .env_remove("DREAM_EMBED_ELIXIR_ROOT")
        .env("ERL_LIBS", "")
        .env("PATH", &clean)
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
