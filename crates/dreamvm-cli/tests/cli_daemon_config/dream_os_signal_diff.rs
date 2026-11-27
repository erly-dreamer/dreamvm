//! Differential for OS signals, DREAM vs the pinned OTP: `os:set_signal/2`
//! and the dispositions the emulator installs at boot.
//!
//! OTP's signal path (`erts/emulator/sys/unix/sys.c`): `erts_set_signal`
//! installs `SIG_IGN`, `SIG_DFL`, or a handler whose dispatcher thread sends
//! `{notify, Signal}` to the process registered as `erl_signal_server`
//! (`signal_notify_requested`). At boot, `erts_sys_unix_later_init` handles
//! SIGTERM and SIGUSR1 and `init_break_handler` handles SIGQUIT; kernel's
//! `erl_signal_handler` turns those into `init:stop/0`,
//! `erlang:halt("Received SIGUSR1")`, and `erlang:halt/0`. Every other
//! signal keeps the OS default action.
//!
//! DREAM used to validate `os:set_signal/2`'s arguments and return `ok`
//! without delivering anything, and its launcher answered SIGTERM, SIGUSR1,
//! and SIGHUP with its own Rust handlers.
//!
//! The fixture `tests/fixtures/os_signal/os_signal_probe.erl` is compiled with
//! the `mise.toml`-pinned OTP. Its gen_event handler replaces kernel's
//! `erl_signal_handler` and appends each event to a file; real `kill(1)`
//! signals drive both nodes. `blocking_user.erl` holds kernel's start before
//! kernel adds that handler.

#[allow(unused_imports)]
use crate::support;

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use support::{dream_bin, otp_root, tempdir, tool_bin};

/// How long a node may take to boot and write its ready file.
const READY: Duration = Duration::from_secs(40);
/// How long a signal may take to show its effect.
const SETTLE: Duration = Duration::from_secs(8);

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("os_signal")
}

#[derive(Clone, Copy, Debug)]
enum Vm {
    Otp,
    Dream,
}

fn erl(vm: Vm, otp_root: &Path) -> Command {
    match vm {
        Vm::Otp => Command::new(tool_bin(otp_root, "erl")),
        Vm::Dream => {
            let mut command = Command::new(dream_bin());
            command.arg("erl");
            command
        }
    }
}

/// Starts `erl -noshell <args>` in `dir`, with output captured to files there.
fn spawn(vm: Vm, otp_root: &Path, dir: &Path, args: &[&str]) -> Child {
    erl(vm, otp_root)
        .arg("-noshell")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(dir.join("stdout")).expect("create stdout"))
        .stderr(std::fs::File::create(dir.join("stderr")).expect("create stderr"))
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {vm:?} erl: {error}"))
}

fn wait_for_file(path: &Path, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn wait_exit(child: &mut Child, budget: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn kill(child: &Child, signal: &str) {
    let status = Command::new("kill")
        .args([&format!("-{signal}"), &child.id().to_string()])
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -{signal} failed");
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn output(dir: &Path) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        read(dir, "stdout"),
        read(dir, "stderr")
    )
}

/// How a node ended: its exit code, or the signal that terminated it.
fn ending(status: Option<ExitStatus>) -> String {
    match status {
        Some(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("exit {code}"),
            (None, Some(signal)) => format!("signal {signal}"),
            (None, None) => format!("{status:?}"),
        },
        None => "still running".to_owned(),
    }
}

/// Events seen, whether the node survived the ignored SIGUSR1, and how the
/// final SIGUSR1 ended it.
fn handle_ignore_default(vm: Vm, otp_root: &Path) -> (String, bool, String) {
    let dir = tempdir("os-signal-sequence");
    let fixture = fixture_dir();
    let dir_arg = dir.to_string_lossy().into_owned();
    let mut child = spawn(
        vm,
        otp_root,
        &dir,
        &[
            "-pa",
            &fixture.to_string_lossy(),
            "-run",
            "os_signal_probe",
            "start",
            &dir_arg,
        ],
    );
    let ready = wait_for_file(&dir.join("ready"), READY);
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{vm:?} never became ready\n{}", output(&dir));
    }

    // handle: the gen_event handler sees the event and switches to ignore.
    kill(&child, "USR1");
    wait_for_file(&dir.join("events"), SETTLE);

    // ignore: the signal is dropped and the node keeps running.
    kill(&child, "USR1");
    std::thread::sleep(Duration::from_secs(1));
    let survived_ignore = child.try_wait().expect("try_wait").is_none();

    // SIGUSR2 is handled; the handler sets SIGUSR1 back to default.
    kill(&child, "USR2");
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline && read(&dir, "events").lines().count() < 2 {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));

    // default: SIGUSR1 terminates the node.
    if survived_ignore {
        kill(&child, "USR1");
    }
    let status = wait_exit(&mut child, SETTLE);
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    (read(&dir, "events"), survived_ignore, ending(status))
}

#[test]
fn set_signal_handle_ignore_default_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let otp = handle_ignore_default(Vm::Otp, &otp_root);
    assert_eq!(
        otp,
        (
            "sigusr1\nsigusr2\n".to_owned(),
            true,
            format!("signal {}", signal_hook::consts::SIGUSR1)
        ),
        "OTP oracle drifted"
    );
    let dream = handle_ignore_default(Vm::Dream, &otp_root);
    assert_eq!(
        dream, otp,
        "DREAM diverges from OTP (events, survived ignore, ending)"
    );
}

fn argument_errors(vm: Vm, otp_root: &Path) -> String {
    let dir = tempdir("os-signal-errors");
    let dir_arg = dir.to_string_lossy().into_owned();
    let mut child = spawn(
        vm,
        otp_root,
        &dir,
        &[
            "-pa",
            &fixture_dir().to_string_lossy(),
            "-run",
            "os_signal_probe",
            "errors",
            &dir_arg,
        ],
    );
    let status = wait_exit(&mut child, READY);
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert_eq!(
        ending(status),
        "exit 0",
        "{vm:?} errors probe\n{}",
        output(&dir)
    );
    read(&dir, "errors")
}

/// OTP checks the option first (`badarg` with `cause => badopt`), then the
/// signal name (`erl_bif_os.c::os_set_signal_2`). `sigint` and, without
/// SIGINFO, `siginfo` are not names `signalterm_to_signum` knows; `sigstop`
/// is accepted although no process can catch it.
///
/// Known red until native-BIF exception lowering carries the `badopt` cause
/// into the error_info map; everything else in the output already matches.
#[test]
fn set_signal_argument_errors_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let otp = argument_errors(Vm::Otp, &otp_root);
    assert!(
        otp.contains("{sigusr1,bogus,error,badarg,\n  #{cause => badopt")
            || otp.contains("{sigusr1,bogus,error,badarg,#{cause => badopt"),
        "OTP oracle drifted:\n{otp}"
    );
    assert_eq!(argument_errors(Vm::Dream, &otp_root), otp);
}

/// How a plain node ends after `signal`.
///
/// Only the ending is compared. The `SIGTERM received - shutting down` report
/// and the `erlang:halt/1` slogan and crash dump that OTP prints belong to
/// the logger and halt paths, not to signal delivery; the handle test above
/// proves delivery to `erl_signal_server` itself.
fn boot_disposition(vm: Vm, otp_root: &Path, signal: &str) -> String {
    let dir = tempdir("os-signal-boot");
    let mut child = spawn(
        vm,
        otp_root,
        &dir,
        &[
            "-eval",
            "ok = file:write_file(\"ready\", <<>>), receive never -> ok end.",
        ],
    );
    if !wait_for_file(&dir.join("ready"), READY) {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{vm:?} never became ready\n{}", output(&dir));
    }
    kill(&child, signal);
    let status = wait_exit(&mut child, SETTLE);
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    ending(status)
}

fn assert_boot_disposition(signal: &str, expected: &str) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let otp = boot_disposition(Vm::Otp, &otp_root, signal);
    assert_eq!(otp, expected, "OTP oracle drifted for SIG{signal}");
    let dream = boot_disposition(Vm::Dream, &otp_root, signal);
    assert_eq!(dream, otp, "DREAM diverges from OTP for SIG{signal}");
}

/// SIGTERM reaches `erl_signal_handler`, which calls `init:stop/0`.
#[test]
fn boot_sigterm_stops_through_init_like_otp() {
    assert_boot_disposition("TERM", "exit 0");
}

/// SIGUSR1 reaches `erl_signal_handler`, which calls
/// `erlang:halt("Received SIGUSR1")`.
#[test]
fn boot_sigusr1_halts_like_otp() {
    assert_boot_disposition("USR1", "exit 1");
}

/// SIGQUIT reaches `erl_signal_handler`, which calls `erlang:halt/0`.
#[test]
fn boot_sigquit_halts_like_otp() {
    assert_boot_disposition("QUIT", "exit 0");
}

/// SIGHUP keeps its default action and terminates the node.
#[test]
fn boot_sighup_terminates_like_otp() {
    assert_boot_disposition("HUP", &format!("signal {}", signal_hook::consts::SIGHUP));
}

/// SIGUSR2 keeps its default action and terminates the node.
#[test]
fn boot_sigusr2_terminates_like_otp() {
    assert_boot_disposition("USR2", &format!("signal {}", signal_hook::consts::SIGUSR2));
}

/// How a node ends after SIGTERM while `blocking_user` holds kernel's start,
/// with `erl_signal_server` registered but no handler added to it yet.
fn sigterm_while_kernel_starts(vm: Vm, otp_root: &Path, settle: Duration) -> String {
    let dir = tempdir("os-signal-kernel-start");
    let mut child = spawn(
        vm,
        otp_root,
        &dir,
        &[
            "-pa",
            &fixture_dir().to_string_lossy(),
            "-user",
            "blocking_user",
        ],
    );
    if !wait_for_file(&dir.join("booting"), READY) {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "{vm:?} never reached the kernel user start\n{}",
            output(&dir)
        );
    }
    kill(&child, "TERM");
    let status = wait_exit(&mut child, settle);
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    ending(status)
}

/// OTP drops a SIGTERM that arrives before kernel adds `erl_signal_handler`:
/// `erl_signal_server` has no handler for the event yet, and the node keeps
/// booting. DREAM's boot is slower, so until it reports the boot started such
/// a SIGTERM cancels the boot with exit 0 instead.
#[test]
fn sigterm_before_kernel_signal_handler_cancels_boot() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_eq!(
        sigterm_while_kernel_starts(Vm::Otp, &otp_root, Duration::from_secs(2)),
        "still running",
        "OTP oracle drifted"
    );
    assert_eq!(
        sigterm_while_kernel_starts(Vm::Dream, &otp_root, SETTLE),
        "exit 0",
        "DREAM did not cancel its boot on SIGTERM"
    );
}
