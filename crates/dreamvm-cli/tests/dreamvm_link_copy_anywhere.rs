//! Copy-anywhere end-to-end proof for `dreamvm link`.
//!
//! Proves the single-binary distribution story:
//!
//!   1. Copy `dreamvm` to a fresh temp directory (simulates "user downloads the
//!      binary and puts it somewhere").
//!   2. Run `<tmp>/dreamvm link` to create the compat symlinks.
//!   3. Invoke the binary THROUGH those symlinks with no disk OTP reachable
//!      (`DREAM_OTP_ROOT` unset, `PATH` containing no real `erl`). The only OTP
//!      source is the blob embedded in the binary at build time.
//!   4. Assert that `erl`, `erlc`, and `escript` all work -- boot from the
//!      embedded OTP and dispatch correctly by symlink basename.
//!
//! ## Failing-test-first rationale
//!
//! Before `dreamvm link` runs, `<tmp>/erl` does not exist, so invoking it
//! fails. The test asserts this failure explicitly (step a) before creating
//! the symlinks and re-asserting success. That gives a clear red -> green
//! transition.
//!
//! ## Why `#[ignore]`
//!
//! This test spawns the real `dreamvm` binary (which needs to be built with
//! `DREAM_EMBED_OTP_ROOT` set so the OTP set is actually embedded), copies it,
//! and runs it multiple times. It is acceptance-tier: heavy (a full erlc +
//! escript run on top of an erl boot), slow (~15-30s), and requires the
//! `embedded-otp` feature (default ON). Run via:
//!
//!   DREAM_EMBED_OTP_ROOT=/home/devuser/.local/share/mise/installs/erlang/29.0.5 \
//!     cargo test -p dreamvm-cli -- --ignored dreamvm_link_copy_anywhere
//!
//! or via `just acceptance`.

#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Path to the `dreamvm` test binary built by cargo.
fn test_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

/// The compat basenames `dreamvm link` is expected to create.
///
/// This list mirrors `link_cmd::COMPAT_BASENAMES`. Kept in sync manually:
/// when a new compat basename is added to the dispatcher + COMPAT_BASENAMES,
/// add it here too. The unit test inside `link_cmd.rs` is the authoritative
/// single-source-of-truth guard; this list is the integration-test check.
const EXPECTED_BASENAMES: &[&str] = &[
    "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "run_erl", "to_erl", "heart",
    "erl_call", "elixir", "elixirc", "iex", "mix",
];

/// Apply the "no disk OTP" environment to `cmd`: clear everything, keep HOME
/// and TERM, set PATH to a minimal set that has no real `erl`. The embedded
/// blob is then the only OTP source.
fn no_disk_otp_env(cmd: &mut Command) -> &mut Command {
    cmd.env_clear()
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/root".into()),
        )
        .env("TERM", "dumb")
        // /usr/bin:/bin intentionally has no Erlang install; DREAM_OTP_ROOT is
        // unset (env_clear) so the embedded blob is the only OTP source.
        .env("PATH", "/usr/bin:/bin")
}

/// Probe whether this binary carries an embedded OTP set by doing a minimal
/// boot with no disk OTP. Returns `true` when the binary has the embed, `false`
/// when it was built without `--features embedded-otp`.
fn binary_has_embedded_otp(bin: &Path) -> bool {
    let out = no_disk_otp_env(
        Command::new(bin)
            .arg("erl")
            .arg("-noshell")
            .arg("-eval")
            .arg("halt(0)."),
    )
    .output()
    .expect("spawn dreamvm erl probe");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // No embedded OTP -> the binary prints "no embedded OTP" and exits non-zero.
    !combined.contains("no embedded OTP")
}

/// Run an output-capturing `Command`, return (combined stdout+stderr, ExitStatus).
fn run_cmd(cmd: &mut Command) -> (String, std::process::ExitStatus) {
    let out = cmd.output().expect("spawn command");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (combined, out.status)
}

// ---------------------------------------------------------------------------
// Acceptance: copy-anywhere e2e proof
// ---------------------------------------------------------------------------

/// Copy-anywhere proof: copy the binary, run `dreamvm link`, confirm the
/// symlinks dispatch correctly through the embedded OTP with no disk install.
///
/// Steps:
///   (a) Before `dreamvm link`: `<tmp>/erl` does not exist -> spawn fails.
///   (b) `<tmp>/dreamvm link` creates all compat symlinks.
///   (c) `<tmp>/erl -noshell -eval 'io:format("OK~n"),halt(0).'` prints "OK".
///   (d) `<tmp>/erlc <tiny.erl>` writes a `.beam`.
///   (e) `<tmp>/escript <tiny.escript>` prints "ESCRIPT_OK".
#[test]
#[ignore = "acceptance-tier: spawns the real binary, requires embedded-otp feature + DREAM_EMBED_OTP_ROOT at build time; run via `cargo test -- --ignored` or `just acceptance`"]
fn dreamvm_link_copy_anywhere_embedded_otp() {
    let bin = test_binary();
    assert!(bin.is_file(), "test binary missing: {}", bin.display());

    // Skip cleanly when the binary has no embedded OTP (a --no-default-features
    // build). The test is meaningless without the embed.
    if !binary_has_embedded_otp(&bin) {
        eprintln!(
            "skip: dreamvm_link_copy_anywhere_embedded_otp -- binary was built \
             without the embedded-otp feature (build with DREAM_EMBED_OTP_ROOT set \
             and the default features)."
        );
        return;
    }

    // ----- Setup: copy the binary to a fresh temp dir -----
    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let copied_bin = tmp.path().join("dreamvm");
    std::fs::copy(&bin, &copied_bin).expect("copy dreamvm binary to tempdir");
    // Make the copy executable.
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&copied_bin)
            .expect("stat copied binary")
            .permissions();
        perms.set_mode(perms.mode() | 0o111);
        std::fs::set_permissions(&copied_bin, perms).expect("chmod copied binary");
    }

    let erl_link = tmp.path().join("erl");
    let erlc_link = tmp.path().join("erlc");
    let escript_link = tmp.path().join("escript");

    // ----- (a) BEFORE `dreamvm link`: `<tmp>/erl` must not exist -----
    // The spawn must fail with an OS "not found" error -- the file does not
    // exist yet. This is the failing-test-first step: symlink dispatch cannot
    // work before the symlinks are created.
    {
        assert!(
            erl_link.symlink_metadata().is_err(),
            "precondition: <tmp>/erl must not exist before `dreamvm link`"
        );
        let spawn_result = no_disk_otp_env(
            Command::new(&erl_link)
                .arg("-noshell")
                .arg("-eval")
                .arg("halt(0)."),
        )
        .output();
        assert!(
            spawn_result.is_err(),
            "spawn of nonexistent <tmp>/erl must return Err (no such file); \
             got: {:?}",
            spawn_result
        );
    }

    // ----- (b) `<tmp>/dreamvm link` creates all compat symlinks -----
    {
        let (output, status) = run_cmd(
            Command::new(&copied_bin)
                .arg("link")
                .current_dir(tmp.path()),
        );
        assert!(
            status.success(),
            "`dreamvm link` exited non-zero; output:\n{output}"
        );
        // Every compat name must appear in the output as "created".
        for name in EXPECTED_BASENAMES {
            assert!(
                output.contains(name),
                "`dreamvm link` output must mention `{name}`; got:\n{output}"
            );
        }
    }

    // Verify the symlinks are RELATIVE (target is bare "dreamvm", not a path).
    for name in EXPECTED_BASENAMES {
        let link = tmp.path().join(name);
        assert!(
            link.symlink_metadata()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
            "`{name}` must be a symlink after `dreamvm link`"
        );
        let target = std::fs::read_link(&link).expect("read_link");
        assert_eq!(
            target.as_os_str(),
            "dreamvm",
            "symlink `{name}` must point at the RELATIVE target `dreamvm`; \
             got `{}`",
            target.display()
        );
    }

    // Idempotency: second `dreamvm link` must succeed and report "exists".
    {
        let (output2, status2) = run_cmd(
            Command::new(&copied_bin)
                .arg("link")
                .current_dir(tmp.path()),
        );
        assert!(
            status2.success(),
            "second `dreamvm link` exited non-zero; output:\n{output2}"
        );
        assert!(
            output2.contains("exists"),
            "second `dreamvm link` must report `exists` for already-correct \
             symlinks; output:\n{output2}"
        );
    }

    // ----- (c) `<tmp>/erl -noshell -eval 'io:format("OK~n"),halt(0).'` -----
    // Boots from the embedded OTP; dispatches as `erl` by symlink basename.
    {
        let (output, status) = run_cmd(no_disk_otp_env(
            Command::new(&erl_link)
                .arg("-noshell")
                .arg("-eval")
                .arg("io:format(\"OK~n\"),halt(0)."),
        ));
        assert!(
            status.success(),
            "<tmp>/erl via symlink exited non-zero; output:\n{output}"
        );
        assert!(
            output.contains("OK"),
            "<tmp>/erl must print `OK` (dispatch by `erl` symlink, boot from \
             embedded OTP); output:\n{output}"
        );
    }

    // ----- (d) `<tmp>/erlc <tiny.erl>` writes a `.beam` -----
    {
        let src = tmp.path().join("copy_anywhere_probe.erl");
        std::fs::write(
            &src,
            b"-module(copy_anywhere_probe).\n\
              -export([hello/0]).\n\
              hello() -> ok.\n",
        )
        .expect("write .erl source");

        let (output, status) = run_cmd(no_disk_otp_env(
            Command::new(&erlc_link).arg(&src).current_dir(tmp.path()),
        ));
        assert!(
            status.success(),
            "<tmp>/erlc via symlink exited non-zero; output:\n{output}"
        );
        let beam = tmp.path().join("copy_anywhere_probe.beam");
        assert!(
            beam.is_file(),
            "<tmp>/erlc must write copy_anywhere_probe.beam (dispatch by `erlc` \
             symlink, compile from embedded OTP); output:\n{output}"
        );
    }

    // ----- (e) `<tmp>/escript <tiny.escript>` prints "ESCRIPT_OK" -----
    {
        let script = tmp.path().join("copy_anywhere.escript");
        std::fs::write(
            &script,
            b"#!/usr/bin/env escript\n\
              main(_) ->\n\
                  io:format(\"ESCRIPT_OK~n\"),\n\
                  halt(0).\n",
        )
        .expect("write escript");
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(perms.mode() | 0o111);
            std::fs::set_permissions(&script, perms).unwrap();
        }

        let (output, status) = run_cmd(no_disk_otp_env(Command::new(&escript_link).arg(&script)));
        assert!(
            status.success(),
            "<tmp>/escript via symlink exited non-zero; output:\n{output}"
        );
        assert!(
            output.contains("ESCRIPT_OK"),
            "<tmp>/escript must print `ESCRIPT_OK` (dispatch by `escript` \
             symlink, run from embedded OTP); output:\n{output}"
        );
    }
}

// ---------------------------------------------------------------------------
// Acceptance: `--list` dry-run
// ---------------------------------------------------------------------------

/// `dreamvm link --list` enumerates the compat basenames and exits 0 without
/// touching the filesystem.
#[test]
#[ignore = "acceptance-tier: spawns the real binary; run via `cargo test -- --ignored` or `just acceptance`"]
fn dreamvm_link_list_is_dry_run() {
    let bin = test_binary();
    assert!(bin.is_file(), "test binary missing: {}", bin.display());

    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let (output, status) = run_cmd(Command::new(&bin).arg("link").arg("--list").arg(tmp.path()));
    assert!(
        status.success(),
        "`dreamvm link --list` exited non-zero; output:\n{output}"
    );
    // Every compat name appears in the output.
    for name in EXPECTED_BASENAMES {
        assert!(
            output.contains(name),
            "`dreamvm link --list` must mention `{name}` in its dry-run output; \
             got:\n{output}"
        );
    }
    // No actual symlinks created.
    for name in EXPECTED_BASENAMES {
        let path = tmp.path().join(name);
        assert!(
            path.symlink_metadata().is_err(),
            "`dreamvm link --list` must not create `{name}` on disk (dry-run)"
        );
    }
}

// ---------------------------------------------------------------------------
// Acceptance: `--force` replaces a stale symlink
// ---------------------------------------------------------------------------

/// Without `--force`, a stale symlink (wrong target) is an error. With
/// `--force`, it is replaced.
#[test]
#[ignore = "acceptance-tier: spawns the real binary; run via `cargo test -- --ignored` or `just acceptance`"]
fn dreamvm_link_force_replaces_stale_symlink() {
    let bin = test_binary();
    assert!(bin.is_file(), "test binary missing: {}", bin.display());

    let tmp = tempfile::TempDir::new().expect("create tempdir");
    // Plant a stale symlink for "erl" (wrong target).
    let erl_link = tmp.path().join("erl");
    symlink("old_wrong_target", &erl_link).expect("create stale symlink");

    // Without --force: must exit non-zero and mention the problem.
    {
        let (output, status) = run_cmd(Command::new(&bin).arg("link").arg(tmp.path()));
        assert!(
            !status.success(),
            "`dreamvm link` without --force on a stale symlink must exit non-zero; \
             output:\n{output}"
        );
        // The error output must reference `erl` or `--force`.
        assert!(
            output.contains("erl") || output.contains("--force") || output.contains("stale"),
            "error output must mention the stale symlink or --force; got:\n{output}"
        );
    }
    // Stale symlink unchanged.
    {
        let target = std::fs::read_link(&erl_link).expect("read_link after failed link");
        assert_eq!(
            target.as_os_str(),
            "old_wrong_target",
            "stale symlink must remain unchanged without --force"
        );
    }

    // With --force: replaces the stale symlink.
    {
        let (output, status) = run_cmd(
            Command::new(&bin)
                .arg("link")
                .arg("--force")
                .arg(tmp.path()),
        );
        assert!(
            status.success(),
            "`dreamvm link --force` exited non-zero; output:\n{output}"
        );
    }
    {
        let target = std::fs::read_link(&erl_link).expect("read_link after --force");
        assert!(
            target.is_relative(),
            "after --force, `erl` must use a relative target; got `{}`",
            target.display()
        );
        assert_eq!(
            erl_link
                .parent()
                .unwrap()
                .join(&target)
                .canonicalize()
                .unwrap(),
            bin.canonicalize().unwrap(),
            "after --force, `erl` must resolve to the current DREAM executable"
        );
    }
}
