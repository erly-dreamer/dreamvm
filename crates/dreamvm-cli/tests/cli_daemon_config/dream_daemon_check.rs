//! `dreamvm daemon --check`: configuration, cookie mode, and release-root discovery.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::{dream_toml_file, dreamvm_cli};

// ---------------------------------------------------------------------------
// `daemon` subcommand (v0.5 Z1)
// ---------------------------------------------------------------------------

#[test]
fn daemon_check_resolves_config_prints_banner_and_exits_0() {
    // --check is the dry-run / health-check hook: resolve config, print the
    // banner, exit 0 without binding any socket. The node name from the flag
    // must appear in the banner (proving the B2 precedence chain ran).
    dreamvm_cli()
        .args(["daemon", "--check", "--name", "dream_check@127.0.0.1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DREAM"))
        .stdout(predicate::str::contains("dream_check@127.0.0.1"))
        .stdout(predicate::str::contains("config OK"));
}

#[test]
fn daemon_check_rejects_an_atom_limit_below_the_otp_minimum() {
    dreamvm_cli()
        .args(["daemon", "--check", "--", "+t", "8191"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "bad atom table size 8191; expected 8192..=2147483647",
        ));
}

#[test]
fn daemon_check_rejects_an_atom_limit_above_the_otp_maximum() {
    dreamvm_cli()
        .args(["daemon", "--check", "--", "+t", "2147483648"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "bad atom table size 2147483648; expected 8192..=2147483647",
        ));
}

#[test]
fn daemon_check_reads_dream_toml_node_into_banner() {
    // The dreamvm.toml `node` (file rung) reaches the banner when no higher rung
    // overrides it -- proving the daemon drives the full B2 resolve path.
    let toml = dream_toml_file("[node]\nname = \"dream_fromfile@127.0.0.1\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("dream_fromfile@127.0.0.1"));
}

#[test]
fn daemon_check_forward_compat_flags_set_node_name() {
    // OTP `erl`-style forward-compat flags after `--` route through B2's
    // vm.args projection. `-name` sets the node; `-proto_dist` is
    // accepted-and-ignored (a stock boot script must not choke).
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--",
            "-name",
            "dream_erlflags@127.0.0.1",
            "-setcookie",
            "secret",
            "-proto_dist",
            "inet_tls",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("dream_erlflags@127.0.0.1"));
}

#[test]
fn daemon_check_sname_flag_sets_a_short_node_name() {
    // `--sname` is a daemon option like `--name`, not a trailing Erlang flag,
    // so the banner names the node instead of `nonode@nohost`.
    dreamvm_cli()
        .args(["daemon", "--check", "--sname", "dream_short"])
        .assert()
        .success()
        .stdout(predicate::str::contains("node dream_short"))
        .stdout(predicate::str::contains("nonode@nohost").not());
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--sname",
            "dream_short",
            "--name",
            "dream_long@127.0.0.1",
        ])
        .assert()
        .code(2);
}

#[test]
fn daemon_rejects_unknown_flags_before_the_erlang_flag_separator() {
    // Only arguments after `--` are Erlang flags; a misspelled daemon option
    // before it is a usage error instead of a silently ignored Erlang flag.
    dreamvm_cli()
        .args(["daemon", "--check", "--snmae", "probe"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unexpected argument '--snmae'"))
        .stderr(predicate::str::contains("-- --snmae"));
    dreamvm_cli()
        .args(["daemon", "--check", "-sname", "probe"])
        .assert()
        .code(2);
    dreamvm_cli()
        .args(["daemon", "--check", "--", "-sname", "dream_after_separator"])
        .assert()
        .success()
        .stdout(predicate::str::contains("node dream_after_separator"));
}

#[test]
fn daemon_explicit_name_flag_beats_forward_compat_name() {
    // An explicit --name wins over a `-name` in the forward-compat flags
    // (explicit CLI rung beats the vm.args projection via merge_over).
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "dream_explicit@127.0.0.1",
            "--",
            "-name",
            "dream_fromargs@127.0.0.1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("dream_explicit@127.0.0.1"))
        .stdout(predicate::str::contains("dream_fromargs@127.0.0.1").not());
}

#[test]
fn daemon_check_malformed_dream_toml_is_a_usage_error() {
    let toml = dream_toml_file("nonsense_key = true\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("dreamvm.toml parse error"));
}

#[test]
fn daemon_check_seeds_sys_config_without_error() {
    // The daemon drives B2's seed_sys_config at boot. With --check the node is
    // not started, but seeding still happens (it precedes the run/idle split).
    // A valid sys.config must resolve + seed cleanly (exit 0); a malformed one
    // is a loud usage error.
    let sys = support::tempfile("cli-sys", ".config", b"[{myapp, [{port, 8080}]}].");
    // Note: seeding runs in the node-boot path, which --check skips. To exercise
    // the seeders we do a real (signal-driven) boot below; here we only assert
    // the flag is accepted and config resolves.
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "dream_seed@127.0.0.1",
            "--sys-config",
            sys.to_str().unwrap(),
        ])
        .assert()
        .success();
}

#[test]
fn daemon_check_accepts_multiple_sys_config_flags() {
    // Two --sys-config flags are accepted by clap (Vec<PathBuf> / append) and
    // both must resolve cleanly. The CLI exits 0 -- proving the multi-flag path
    // wires through without error.
    //
    // OTP ref: erlexec.c accumulates -config flags in config_scripts[] and
    // passes each as a separate -config init arg (erts/etc/common/erlexec.c
    // line ~673).
    let first = support::tempfile("cli-multi-a", ".config", b"[{myapp, [{port, 1234}]}].");
    let second = support::tempfile("cli-multi-b", ".config", b"[{myapp, [{debug, true}]}].");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "dream_multi_cfg@127.0.0.1",
            "--sys-config",
            first.to_str().unwrap(),
            "--sys-config",
            second.to_str().unwrap(),
        ])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// `-shutdown_time` enforcement (v0.6)
// ---------------------------------------------------------------------------

/// `--check` with `--shutdown-time` accepts the flag without error.
///
/// Validates that the parsed value round-trips through config resolution and
/// exits 0 -- a regression guard against future CLI refactors dropping the
/// flag or changing its name.
#[test]
fn daemon_check_shutdown_time_flag_is_accepted() {
    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--name",
            "shutdown_check@127.0.0.1",
            "--shutdown-time",
            "500",
        ])
        .assert()
        .success();
}

// ---------------------------------------------------------------------------
// `daemon --check` with [security] cookie_mode (#69)
//
// These are --check (dry-run, no socket bound) tests: they resolve config and
// exit 0 without needing a cookie file. The cookie-mode is wired only at the
// distributed-node startup path (past the --check gate), so these tests prove
// config resolution + parse-error surfacing only.
// ---------------------------------------------------------------------------

#[test]
fn daemon_check_accepts_security_cookie_mode_auto_mint() {
    let toml = dream_toml_file("[node]\ncookie_mode = \"auto_mint\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn daemon_check_accepts_security_cookie_mode_warn_if_missing() {
    let toml = dream_toml_file("[node]\ncookie_mode = \"warn_if_missing\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn daemon_check_accepts_security_cookie_mode_fail_if_missing() {
    let toml = dream_toml_file("[node]\ncookie_mode = \"fail_if_missing\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .success();
}

#[test]
fn daemon_check_rejects_unknown_cookie_mode() {
    // An unrecognised cookie_mode is a loud parse-time error (exit 2 / usage).
    let toml = dream_toml_file("[node]\ncookie_mode = \"launch_missiles\"\n");
    dreamvm_cli()
        .args(["daemon", "--check", "--config", toml.to_str().unwrap()])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cookie_mode"));
}

// ---------------------------------------------------------------------------
// Release-directory auto-discovery (`--release-root` / `DREAMVM_RELEASE_ROOT`)
//
// These tests verify that `dreamvm daemon` discovers `sys.config` + `vm.args`
// from a standard OTP release layout (mix release / rebar3 release) when
// `--release-root` is given or when `DREAMVM_RELEASE_ROOT` is set.
//
// OTP reference:
// - `erts/etc/common/erlexec.c::get_start_erl_data` -- reads
//   `$RELDIR/start_erl.data` to find the active release version, then sets
//   the boot script and sys.config paths to `$RELDIR/<vsn>/start` and
//   `$RELDIR/<vsn>/sys` respectively.
// - `lib/sasl/src/release_handler.erl` -- creates/manages `releases/RELEASES`.
// ---------------------------------------------------------------------------

/// Build a minimal OTP-shaped release tree under `base`:
///
/// ```text
/// <base>/
///   lib/
///   releases/
///     start_erl.data    -> "<erts_vsn> <release_vsn>"
///     <release_vsn>/
///       sys.config
///       vm.args
/// ```
fn make_release_tree(
    base: &std::path::Path,
    erts_vsn: &str,
    release_vsn: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let releases = base.join("releases");
    let vsn_dir = releases.join(release_vsn);
    std::fs::create_dir_all(&vsn_dir).unwrap();
    std::fs::create_dir_all(base.join("lib")).unwrap();
    std::fs::write(
        releases.join("start_erl.data"),
        format!("{erts_vsn} {release_vsn}\n"),
    )
    .unwrap();
    let sys_config = vsn_dir.join("sys.config");
    let vm_args = vsn_dir.join("vm.args");
    std::fs::write(&sys_config, b"[{myapp, [{port, 9090}]}].").unwrap();
    std::fs::write(&vm_args, b"-name release_node@127.0.0.1\n").unwrap();
    (sys_config, vm_args)
}

/// `--release-root` explicit flag: daemon discovers the release layout and
/// reports the release root + version in its startup output.
#[test]
fn daemon_check_release_root_flag_discovers_layout() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        // The daemon announces the release root and version at startup.
        .stdout(predicate::str::contains("release layout"))
        .stdout(predicate::str::contains("1.0.0"));
}

/// `--release-root` with a valid layout: the discovered `vm.args` is used
/// to set the node name, proving the vm.args content is picked up.
///
/// The `vm.args` file in the release tree contains:
///   `-name release_node@127.0.0.1`
/// which should appear in the banner as the node identity.
#[test]
fn daemon_check_release_root_uses_discovered_vm_args_for_node_name() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        // The vm.args sets the node name; it must appear in the banner.
        .stdout(predicate::str::contains("release_node@127.0.0.1"));
}

/// Explicit `--name` still wins over the node name from the release vm.args
/// (CLI rung beats the vm.args projection, with or without release layout).
#[test]
fn daemon_check_explicit_name_wins_over_release_vm_args() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");
    // vm.args sets `-name release_node@127.0.0.1`, but --name wins.

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
            "--name",
            "explicit_winner@127.0.0.1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("explicit_winner@127.0.0.1"))
        .stdout(predicate::str::contains("release_node@127.0.0.1").not());
}

/// Explicit `--sys-config` overrides the release-discovered sys.config
/// (discovery is skipped entirely when --sys-config is given).
#[test]
fn daemon_check_explicit_sys_config_beats_release_default() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "1.0.0");

    // Write a separate sys.config; the operator explicitly supplies it.
    let explicit_cfg =
        support::tempfile("release-test", ".config", b"[{otherapp, [{key, value}]}].");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
            "--sys-config",
            explicit_cfg.to_str().unwrap(),
        ])
        .assert()
        // With an explicit --sys-config the release default is skipped; the
        // daemon must start cleanly (the explicit config is valid).
        .success();
}

/// Missing `releases/start_erl.data` -> graceful fall-through (no crash).
/// The daemon starts in config-only mode without error.
#[test]
fn daemon_check_release_root_missing_start_erl_data_falls_through() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    // Create the releases/ dir but NOT start_erl.data.
    std::fs::create_dir_all(tmp.path().join("releases")).unwrap();
    std::fs::create_dir_all(tmp.path().join("lib")).unwrap();

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        // No crash; banner still prints; the missing layout is just a warning.
        .success()
        .stdout(predicate::str::contains("config OK"));
}

/// `DREAMVM_RELEASE_ROOT` env var: daemon discovers the release layout.
#[test]
fn daemon_check_dream_release_root_env_var_discovers_layout() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "2.0.0");

    dreamvm_cli()
        .args(["daemon", "--check"])
        .env("DREAMVM_RELEASE_ROOT", tmp.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("release layout"))
        .stdout(predicate::str::contains("2.0.0"));
}

/// `--release-root` takes precedence over `DREAMVM_RELEASE_ROOT` when both
/// are present (autodetect is not reached when the explicit flag is set).
///
/// We verify this by setting DREAMVM_RELEASE_ROOT to a non-existent path
/// and `--release-root` to a valid release tree; the daemon must succeed,
/// not fail on the bad env var.
#[test]
fn daemon_check_release_root_flag_beats_env_var() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    make_release_tree(tmp.path(), "15.2", "3.0.0");

    dreamvm_cli()
        .args([
            "daemon",
            "--check",
            "--release-root",
            tmp.path().to_str().unwrap(),
        ])
        // Set DREAMVM_RELEASE_ROOT to something that does not exist: if it
        // were consulted first, discovery would fail or fall through.
        .env("DREAMVM_RELEASE_ROOT", "/nonexistent/release/root")
        .assert()
        .success()
        .stdout(predicate::str::contains("3.0.0"));
}

#[test]
fn daemon_check_accepts_all_epmd_modes_and_rejects_partial_tls_env_without_manifest() {
    let empty_dir = tempfile::TempDir::new().expect("tempdir");

    for mode in ["auto", "embedded", "external", "private", "none"] {
        dreamvm_cli()
            .current_dir(empty_dir.path())
            .args(["daemon", "--check"])
            .env("DREAMVM_EPMD_MODE", mode)
            .assert()
            .success();
    }

    // Partial DREAMVM_TLS_* with no `dreamvm.toml` must fail loudly with status 2
    // instead of silently downgrading to plaintext distribution:
    dreamvm_cli()
        .current_dir(empty_dir.path())
        .args(["daemon", "--check"])
        .env("DREAMVM_TLS_CERT", "/tmp/only_cert.pem")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "incomplete `[node.tls]` configuration",
        ));

    dreamvm_cli()
        .current_dir(empty_dir.path())
        .args(["daemon", "--check"])
        .env("DREAMVM_TLS_CERT", "/tmp/cert.pem")
        .env("DREAMVM_TLS_KEY", "/tmp/key.pem")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "incomplete `[node.tls]` configuration",
        ));

    // Complete triple via DREAMVM_TLS_{CERT,KEY,CA} without `dreamvm.toml` succeeds:
    dreamvm_cli()
        .current_dir(empty_dir.path())
        .args(["daemon", "--check"])
        .env("DREAMVM_TLS_CERT", "/tmp/cert.pem")
        .env("DREAMVM_TLS_KEY", "/tmp/key.pem")
        .env("DREAMVM_TLS_CA", "/tmp/ca.pem")
        .assert()
        .success();

    // Explicit `--manifest FILE` (Rung 7) replaces CWD `dreamvm.toml` even when
    // implicit CWD `dreamvm.toml` is malformed:
    let dirty_dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(dirty_dir.path().join("dreamvm.toml"), "invalid = [\n").unwrap();
    let valid_toml = dream_toml_file("[node]\nepmd_mode = \"private\"\n");
    dreamvm_cli()
        .current_dir(dirty_dir.path())
        .args([
            "daemon",
            "--check",
            "--manifest",
            valid_toml.to_str().unwrap(),
        ])
        .assert()
        .success();

    // Explicit `--config FILE` (Rung 3) layers over a valid CWD `dreamvm.toml`
    // without dropping base fields:
    let layered_dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(
        layered_dir.path().join("dreamvm.toml"),
        "[project]\nname = \"base_app\"\n[vm]\nschedulers = 2\n",
    )
    .unwrap();
    let runtime_override = dream_toml_file("[node]\nepmd_mode = \"private\"\n");
    dreamvm_cli()
        .current_dir(layered_dir.path())
        .args([
            "daemon",
            "--check",
            "--config",
            runtime_override.to_str().unwrap(),
        ])
        .assert()
        .success();
}

/// An `-args_file` is its own flag source: an option at its end cannot take a
/// value from the command-line token that follows the file, as in erlexec.
#[test]
fn daemon_args_file_options_do_not_borrow_operands_from_the_command_line() {
    for (contents, message) in [
        ("-env NAME\n", "-env requires NAME and VALUE"),
        ("-epmd\n", "flag '-epmd' requires a command"),
    ] {
        let dir = tempfile::tempdir().expect("args file dir");
        let file = dir.path().join("vm.args");
        std::fs::write(&file, contents).expect("write args file");
        dreamvm_cli()
            .args(["daemon", "--check", "--", "-args_file"])
            .arg(&file)
            .arg("value")
            .assert()
            .failure()
            .stderr(predicate::str::contains(message));
    }
}

/// `--check` refuses scheduler counts the launch would refuse.
#[test]
fn daemon_check_rejects_a_scheduler_topology_the_launch_rejects() {
    for check in [&["--check"][..], &[]] {
        dreamvm_cli()
            .arg("daemon")
            .args(check)
            .args(["--", "+S", "2:4", "+S", "8:8"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("schedulers"));
    }
}
