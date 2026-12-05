//! Helpers shared by the CLI launcher, daemon, and toolchain tests.
//!
//! Tests opt in with `use support::cli::{...}` after `mod support;`.

use assert_cmd::Command;

/// Return a `Command` pointed at the `dreamvm-cli` binary.
pub fn dreamvm_cli() -> Command {
    Command::cargo_bin("dreamvm").expect("dreamvm-cli binary must be built")
}

#[cfg(unix)]
pub struct CapturedOutput {
    pub status: std::process::ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

#[cfg(unix)]
pub fn command_output_with_timeout(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    context: &str,
) -> CapturedOutput {
    let run = dreamvm_test::toolchain::spawn_bounded(&mut command).wait(timeout);
    if run.timed_out {
        panic!(
            "{context} did not exit within {timeout:?}\nstatus: {:?}\nstdout:\n{}\nstderr:\n{}",
            run.status, run.stdout, run.stderr
        );
    }
    CapturedOutput {
        status: run.status,
        stdout: run.stdout,
        stderr: run.stderr,
    }
}

/// [`command_output_with_timeout`] for a child that needs an open standard
/// input, as a terminal provides (`ct_run` starts OTP's shell, which ends the
/// node at end of input). The pipe stays open until the child exits.
#[cfg(unix)]
pub fn command_output_with_open_stdin(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    context: &str,
) -> CapturedOutput {
    let run = dreamvm_test::toolchain::spawn_bounded_with_input(&mut command, b"").wait(timeout);
    if run.timed_out {
        panic!(
            "{context} did not exit within {timeout:?}\nstatus: {:?}\nstdout:\n{}\nstderr:\n{}",
            run.status, run.stdout, run.stderr
        );
    }
    CapturedOutput {
        status: run.status,
        stdout: run.stdout,
        stderr: run.stderr,
    }
}

#[cfg(unix)]
pub fn command_output_with_timeout_drained(
    command: std::process::Command,
    timeout: std::time::Duration,
    context: &str,
) -> CapturedOutput {
    command_output_with_timeout(command, timeout, context)
}

#[cfg(unix)]
pub fn compat_path_symlink_dir() -> tempfile::TempDir {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::TempDir::new().expect("create compat PATH tempdir");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    for name in [
        "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "run_erl", "to_erl", "heart",
        "elixir", "elixirc", "iex", "mix",
    ] {
        symlink(&bin, tmp.path().join(name))
            .unwrap_or_else(|e| panic!("create {name} compat symlink: {e}"));
    }
    tmp
}

#[cfg(unix)]
pub fn path_with_prepended(dir: &std::path::Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).expect("join PATH entries")
}

#[cfg(unix)]
pub fn dream_path_command(name: &str, path: &std::ffi::OsStr) -> std::process::Command {
    let mut command = std::process::Command::new(name);
    command
        .env("PATH", path)
        .env("DREAMVM_LOG", "warn")
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT");
    command
}

pub const DIALYZER_OTP29_OPTIONS: &[&str] = &[
    "-c",
    "--com",
    "-r",
    "--input_list_file",
    "--apps",
    "--warning_apps",
    "-o",
    "--output",
    "--raw",
    "--src",
    "-D",
    "-I",
    "-pa",
    "--output_plt",
    "--plt",
    "--plts",
    "--build_plt",
    "--add_to_plt",
    "--remove_from_plt",
    "--check_plt",
    "-n",
    "--no_check_plt",
    "--incremental",
    "--plt_info",
    "--get_warnings",
    "--dump_callgraph",
    "--dump_full_dependencies_graph",
    "--error_location",
    "--fullpath",
    "--no_indentation",
    "--statistics",
    "--metrics_file",
    "-q",
    "--quiet",
    "--verbose",
    "-h",
    "--help",
    "-v",
    "--version",
    "-Wno_return",
    "-Wno_unused",
    "-Wno_improper_lists",
    "-Wno_fun_app",
    "-Wno_match",
    "-Wno_opaque",
    "-Wno_fail_call",
    "-Wno_contracts",
    "-Wno_behaviours",
    "-Wno_missing_calls",
    "-Wno_undefined_callbacks",
    "-Wunknown",
    "-Wno_unknown",
    "-Wunmatched_returns",
    "-Werror_handling",
    "-Wunderspecs",
    "-Wno_underspecs",
    "-Wextra_return",
    "-Wno_extra_return",
    "-Wmissing_return",
    "-Wno_missing_return",
    "-Woverlapping_contract",
    "-Wopaque_union",
    "-Woverspecs",
    "-Wspecdiffs",
];

pub fn help_mentions_option(help: &str, option: &str) -> bool {
    help.split_ascii_whitespace().any(|word| {
        word.trim_matches(|character| matches!(character, ',' | ';' | '[' | ']' | '(' | ')'))
            == option
    })
}

/// Write `contents` to a fresh temp `dreamvm.toml` and return its path.
pub fn dream_toml_file(contents: &str) -> super::TempFile {
    super::tempfile("cli-config", ".toml", contents.as_bytes())
}

/// Collect all `*/ebin` dirs under `root/lib/` (OTP/Elixir layout).
pub fn collect_ebins_from_root(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let lib = root.join("lib");
    let read_root = if lib.is_dir() { &lib } else { root };
    let Ok(rd) = std::fs::read_dir(read_root) else {
        return Vec::new();
    };
    let mut out: Vec<std::path::PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

/// Spawn the `dreamvm` binary through a symlink named `name` with `args`, let
/// it boot, send SIGTERM, and return its `(ExitStatus, stdout, stderr)`.
///
/// Invoking the binary as `erl` must route OTP-style flags such as `+B` and
/// `-noshell` to the OTP-compat parser rather than to clap, so the child keeps
/// running until signalled instead of exiting with a usage error. See
/// [`boot_then_sigterm`] for the shutdown and retry contract.
#[cfg(unix)]
pub fn symlink_dispatch_then_sigterm(
    name: &str,
    args: &[&str],
) -> (std::process::ExitStatus, String, String) {
    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let link = tmp.path().join(name);
    std::os::unix::fs::symlink(assert_cmd::cargo::cargo_bin("dreamvm"), &link)
        .expect("create symlink");
    boot_then_sigterm(name, || {
        let mut command = std::process::Command::new(&link);
        command.args(args);
        command
    })
}

/// Boot an already-configured `Command` (the caller decides its argv/env/PATH),
/// let it come up, send SIGTERM, and return its `(ExitStatus, stdout, stderr)`.
/// `make_command` is a closure because each retry attempt must respawn a fresh
/// child.
///
/// Readiness is not observed directly: the helper waits a fixed, per-attempt
/// growing delay and checks only that the child is still alive before
/// signalling it. A child killed BY SIGTERM (`code() == None`) is therefore
/// assumed to have been signalled before it installed its handler, and the
/// whole attempt is retried with a longer delay. A clean exit with ANY code is
/// authoritative and returned; the caller asserts on it. An exit before
/// SIGTERM (for example a usage error, exit 2) panics immediately with both
/// captured streams.
#[cfg(unix)]
pub fn boot_then_sigterm(
    name: &str,
    mut make_command: impl FnMut() -> std::process::Command,
) -> (std::process::ExitStatus, String, String) {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    const SIGTERM: i32 = 15;
    const MAX_ATTEMPTS: u32 = 6;

    fn drain(child: &mut Child) -> (String, String) {
        let mut stdout = String::new();
        let mut stderr = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (stdout, stderr)
    }

    for attempt in 1..=MAX_ATTEMPTS {
        let mut child = make_command()
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {name}: {e}"));

        // Scale the pre-SIGTERM boot wait UP with each attempt: a heavy boot path
        // under full-workspace parallel load can take longer than a fixed window
        // to install its SIGTERM handler, so a signal-kill on attempt N gets a
        // longer window on N+1.
        std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));

        // Exited before SIGTERM -> a usage error or boot crash, never the boot
        // race; surface it loud.
        if let Some(status) = child.try_wait().expect("try_wait") {
            let (stdout, stderr) = drain(&mut child);
            panic!(
                "{name} exited prematurely with {status:?}; expected it to be \
                 running (exit 2 is a usage error).\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }

        let pid = child.id().to_string();
        let killed = Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .expect("send SIGTERM");
        assert!(killed.success(), "kill -TERM must succeed");

        // 30s, not 5s: under full-workspace parallel load the OTP-stack boot +
        // graceful SIGTERM drain can exceed a tight deadline. The assertion is
        // correctness (exit-0-on-SIGTERM), not speed.
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(s) = child.try_wait().expect("try_wait") {
                break s;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("{name} did not exit within 30s of SIGTERM");
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let (stdout, stderr) = drain(&mut child);

        // Killed BY the signal (no exit code): assumed to have arrived before
        // the SIGTERM handler was installed, which is not the property under
        // test. Retry with a longer boot wait.
        if status.code().is_none() && status.signal() == Some(SIGTERM) && attempt < MAX_ATTEMPTS {
            eprintln!(
                "{name}: SIGTERM signal-killed the child (attempt {attempt}/{MAX_ATTEMPTS}); retrying"
            );
            continue;
        }
        return (status, stdout, stderr);
    }
    unreachable!("loop body returns or panics on the final attempt")
}
