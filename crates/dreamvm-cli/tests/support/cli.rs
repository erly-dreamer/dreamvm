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
    use std::io::Read;
    use std::process::Stdio;

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {context}: {e}"));

    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().expect("wait after kill");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout).unwrap();
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }

    if timed_out {
        panic!(
            "{context} did not exit within {timeout:?}\nstatus: {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    CapturedOutput {
        status,
        stdout,
        stderr,
    }
}

#[cfg(unix)]
pub fn command_output_with_timeout_drained(
    mut command: std::process::Command,
    timeout: std::time::Duration,
    context: &str,
) -> CapturedOutput {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {context}: {e}"));
    let stdout = child
        .stdout
        .take()
        .expect("Stdio::piped() must provide stdout");
    let stderr = child
        .stderr
        .take()
        .expect("Stdio::piped() must provide stderr");

    let stdout_drain = std::thread::spawn(move || {
        let mut pipe = stdout;
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).expect("read stdout");
        bytes
    });
    let stderr_drain = std::thread::spawn(move || {
        let mut pipe = stderr;
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).expect("read stderr");
        bytes
    });

    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().expect("wait after kill");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let stdout =
        String::from_utf8_lossy(&stdout_drain.join().expect("join stdout drain")).into_owned();
    let stderr =
        String::from_utf8_lossy(&stderr_drain.join().expect("join stderr drain")).into_owned();

    if timed_out {
        panic!(
            "{context} did not exit within {timeout:?}\nstatus: {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    CapturedOutput {
        status,
        stdout,
        stderr,
    }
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
        .env("DREAM_LOG", "warn")
        .env_remove("DREAM_OTP_ROOT")
        .env_remove("DREAM_ELIXIR_ROOT");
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

/// Write `contents` to a fresh temp `dream.toml` and return its path.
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

/// Locate the OTP install selected by this workspace's mise configuration.
pub fn mise_otp_root_dir() -> Option<std::path::PathBuf> {
    static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| mise_tool_root("erlang")).clone()
}

/// Locate the Elixir install selected by this workspace's mise configuration.
pub fn mise_elixir_root_dir() -> Option<std::path::PathBuf> {
    static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| mise_tool_root("elixir")).clone()
}

/// Locate the Gleam install selected by this workspace's mise configuration.
pub fn mise_gleam_root_dir() -> Option<std::path::PathBuf> {
    static ROOT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| mise_tool_root("gleam")).clone()
}

pub fn mise_tool_root(tool: &str) -> Option<std::path::PathBuf> {
    let output = std::process::Command::new("mise")
        .args(["where", tool])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = std::path::PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    root.is_dir().then_some(root)
}

/// Verify that invoking the binary as `erl` (via a symlink) routes to the
/// OTP-compat flag parser instead of clap subcommands.
///
/// The observable invariant: OTP-style flags like `+B` and `-noshell` must
/// NOT produce a clap "unrecognized argument" exit-2 error. The binary starts
/// in non-distributed daemon mode (no node name configured -> no EPMD) and
/// idles until signalled. We send SIGTERM and assert a clean exit.
///
/// This is the #erl-3 smoke test: it would have caught the regression before
/// the argv[0]-aware dispatch landed (the binary would have exited 2 with
/// clap's error for the unknown `+B` argument).
/// Spawn the `dreamvm-cli` binary symlinked as `name` with `args`, let it boot,
/// send SIGTERM, and return its `(ExitStatus, stdout, stderr)`.
///
/// Retries the whole spawn-and-SIGTERM when the child was terminated BY the
/// SIGTERM signal (`code() == None`) rather than exiting via its own handler.
/// Under full-workspace parallel load the daemon can still be installing its
/// boot SIGTERM handler at the 500ms mark, so a signal-kill is the boot race --
/// NOT the property under test -- and is retried. A clean exit with ANY code is
/// authoritative and returned: a non-zero code (e.g. clap rejecting a flag with
/// exit 2) is a real wiring failure the caller asserts on, never masked by a
/// retry. Premature exit before SIGTERM panics immediately.
#[cfg(unix)]
pub fn symlink_dispatch_then_sigterm(
    name: &str,
    args: &[&str],
) -> (std::process::ExitStatus, String, String) {
    use std::io::Read;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    const SIGTERM: i32 = 15;
    const MAX_ATTEMPTS: u32 = 6;

    for attempt in 1..=MAX_ATTEMPTS {
        let tmp = TempDir::new().expect("create tempdir");
        let link = tmp.path().join(name);
        let bin = assert_cmd::cargo::cargo_bin("dreamvm");
        symlink(&bin, &link).expect("create symlink");

        let mut child = Command::new(&link)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {name}: {e}"));

        // Scale the pre-SIGTERM boot wait UP with each attempt: a heavy boot
        // path (e.g. elixir `-S mix`) under full-workspace parallel load can take
        // longer than a fixed window to install its SIGTERM handler, so a
        // signal-kill (the boot race) on attempt N gets a longer window on N+1.
        std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));

        // Exited before SIGTERM -> a clap usage error (exit 2) or boot crash.
        // That is a real wiring failure, never the boot race; surface it loud.
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!(
                "{name} {args:?} exited prematurely with {status:?} -- expected it to be \
                 running. Likely cause: clap rejected a flag (exit 2 = usage error).\n\
                 stderr: {stderr}"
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
            std::thread::sleep(Duration::from_millis(50));
        };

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

        // Killed BY the signal (no exit code) -> the boot SIGTERM handler had
        // not installed yet: the boot race, not the property under test. Retry.
        if status.code().is_none() && status.signal() == Some(SIGTERM) && attempt < MAX_ATTEMPTS {
            eprintln!(
                "{name}: SIGTERM raced boot (attempt {attempt}/{MAX_ATTEMPTS}, signal-killed) -- retrying"
            );
            continue;
        }
        return (status, stdout, stderr);
    }
    unreachable!("loop body returns or panics on the final attempt")
}

/// Boot an already-configured `Command` (the caller decides its argv/env/PATH),
/// let it come up, send SIGTERM, and return its `(ExitStatus, stdout, stderr)`.
///
/// This is the `symlink_dispatch_then_sigterm` retry pattern factored to accept a
/// pre-built command, for callers that exercise a custom PATH / env (e.g. the
/// compat-PATH symlink discovery smoke). `make_command` is a closure because each
/// retry attempt must respawn a fresh child.
///
/// Same race contract: a signal-kill (`code() == None`, `signal() == SIGTERM`) is
/// the boot window -- the process had not installed its SIGTERM handler yet under
/// parallel load -- so it is retried with a scaled-up pre-SIGTERM wait, NOT the
/// property under test. A clean exit with ANY code is authoritative and returned;
/// the caller asserts on it. Premature exit before SIGTERM panics immediately.
#[cfg(unix)]
pub fn boot_then_sigterm(
    name: &str,
    mut make_command: impl FnMut() -> std::process::Command,
) -> (std::process::ExitStatus, String, String) {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const SIGTERM: i32 = 15;
    const MAX_ATTEMPTS: u32 = 6;

    for attempt in 1..=MAX_ATTEMPTS {
        let mut child = make_command()
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {name}: {e}"));

        // Scale the pre-SIGTERM boot wait UP with each attempt: a heavy boot path
        // under full-workspace parallel load can take longer than a fixed window
        // to install its SIGTERM handler, so a signal-kill (the boot race) on
        // attempt N gets a longer window on N+1.
        std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));

        // Exited before SIGTERM -> a usage error or boot crash, never the boot
        // race; surface it loud.
        if let Some(status) = child.try_wait().expect("try_wait") {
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
            panic!(
                "{name} exited prematurely with {status:?} -- expected it to be \
                 running.\nstdout:\n{stdout}\nstderr:\n{stderr}"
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
            std::thread::sleep(Duration::from_millis(50));
        };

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

        // Killed BY the signal (no exit code) -> the SIGTERM handler had not
        // installed yet: the boot race, not the property under test. Retry.
        if status.code().is_none() && status.signal() == Some(SIGTERM) && attempt < MAX_ATTEMPTS {
            eprintln!(
                "{name}: SIGTERM raced boot (attempt {attempt}/{MAX_ATTEMPTS}, signal-killed) -- retrying"
            );
            continue;
        }
        return (status, stdout, stderr);
    }
    unreachable!("loop body returns or panics on the final attempt")
}
