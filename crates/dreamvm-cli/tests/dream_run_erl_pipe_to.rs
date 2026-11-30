//! `to_erl`, `run_erl`, `pipe_to`, and the detached-launcher heartbeat.

mod support;

use predicates::prelude::*;
#[cfg(unix)]
use support::cli::compat_path_symlink_dir;
use support::cli::dreamvm_cli;

/// Both public launcher forms implement Elixir's detached `run_erl` contract
/// without invoking host Elixir or OTP executables. This speaks the small
/// `to_erl` wire protocol directly: attach, negotiate version 1, evaluate one
/// IEx expression, and halt the VM. The output must be visible both live and in
/// `erlang.log.1`, and VM exit removes the FIFO pair.
#[cfg(unix)]
#[test]
fn iex_pipe_to_works_for_namespaced_and_basename_launchers() {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn write_all(fd: &OwnedFd, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match rustix::io::write(fd, bytes) {
                Ok(count) => bytes = &bytes[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => panic!("write detached IEx pipe: {error}"),
            }
        }
    }

    fn read_until(fd: &OwnedFd, needle: &[u8]) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut received = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            match rustix::io::read(fd, &mut buffer) {
                Ok(0) | Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                Ok(count) => {
                    received.extend_from_slice(&buffer[..count]);
                    if received
                        .windows(needle.len())
                        .any(|window| window == needle)
                    {
                        return received;
                    }
                }
                Err(error) => panic!("read detached IEx pipe: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "detached IEx output did not contain {:?}:\n{}",
                String::from_utf8_lossy(needle),
                String::from_utf8_lossy(&received)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for(path: &std::path::Path, exists: bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while path.exists() != exists {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {} to {}",
                path.display(),
                if exists { "exist" } else { "be removed" }
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_text(path: &std::path::Path, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let contents = std::fs::read_to_string(path).unwrap_or_default();
            if contents.contains(needle) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {} to contain {needle:?}:\n{contents}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    struct ShutdownGuard {
        input: Option<OwnedFd>,
    }

    impl ShutdownGuard {
        fn input(&self) -> &OwnedFd {
            self.input.as_ref().unwrap()
        }

        fn halt(&mut self) {
            if let Some(input) = self.input.take() {
                write_all(&input, b"System.halt(0)\n");
            }
        }
    }

    impl Drop for ShutdownGuard {
        fn drop(&mut self) {
            self.halt();
        }
    }

    let tmp = TempDir::new().expect("create pipe-to tempdir");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let iex_path = tmp.path().join("iex");
    symlink(&bin, &iex_path).expect("create iex symlink");

    for (case, namespaced) in [("namespaced", true), ("basename", false)] {
        let root = tmp.path().join(case);
        let pipe_dir = root.join("pipe");
        let log_dir = root.join("log");
        let dot_iex = root.join("empty.exs");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&dot_iex, "").unwrap();

        let mut command = if namespaced {
            let mut command = std::process::Command::new(&bin);
            command.arg("iex");
            command
        } else {
            std::process::Command::new(&iex_path)
        };
        let launch = command
            .arg("--pipe-to")
            .arg(&pipe_dir)
            .arg(&log_dir)
            .arg("--dot-iex")
            .arg(&dot_iex)
            .env("HOME", &root)
            .output()
            .expect("launch detached IEx");
        assert!(
            launch.status.success(),
            "{case} --pipe-to failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&launch.stdout),
            String::from_utf8_lossy(&launch.stderr)
        );

        let output_pipe = pipe_dir.join("erlang.pipe.1.r");
        let input_pipe = pipe_dir.join("erlang.pipe.1.w");
        wait_for(&output_pipe, true);
        wait_for(&input_pipe, true);

        // `to_erl` opens the server-output side first, then its input side.
        let mut output = open(
            &output_pipe,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open detached IEx output pipe");
        let input = open(
            &input_pipe,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .expect("open detached IEx input pipe");
        let mut shutdown = ShutdownGuard { input: Some(input) };
        write_all(shutdown.input(), b"\x1bl");
        assert_eq!(
            read_until(&output, b"[run_erl v1-0]\n"),
            b"[run_erl v1-0]\n"
        );
        write_all(shutdown.input(), b"\x1b_version=1\x1b\\");

        let marker = format!("DREAM_PIPE_TO_{case}");
        write_all(
            shutdown.input(),
            format!("IO.puts(\"{marker}\")\n").as_bytes(),
        );
        let live = read_until(&output, marker.as_bytes());
        assert!(
            live.windows(marker.len())
                .any(|window| window == marker.as_bytes())
        );

        // A client can otherwise retain arbitrary memory by beginning an APC
        // control frame and never terminating it. Exercise the hard bound on
        // one launcher form, including the diagnostic, detach, and fresh
        // handshake required before any later bytes may reach the PTY.
        if namespaced {
            let mut malformed = b"\x1b_".to_vec();
            malformed.resize(9000, b'x');
            write_all(shutdown.input(), &malformed);
            wait_for_text(
                &log_dir.join("run_erl.log"),
                "detaching pipe client: control frame exceeded 8192 bytes",
            );
            drop(output);
            output = open(
                &output_pipe,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .expect("reopen detached IEx output pipe");
            write_all(shutdown.input(), b"discarded shell input\n\x1bl");
            assert_eq!(
                read_until(&output, b"[run_erl v1-0]\n"),
                b"[run_erl v1-0]\n"
            );
        }
        shutdown.halt();
        drop(output);

        wait_for(&output_pipe, false);
        wait_for(&input_pipe, false);
        let log = std::fs::read(log_dir.join("erlang.log.1")).expect("read detached IEx log");
        assert!(
            log.windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "{case} detached log did not contain marker:\n{}",
            String::from_utf8_lossy(&log)
        );
    }
}

/// Standalone `to_erl` owns a real terminal while attached. This exercises the
/// exact OTP termios profile, the v1 initial and post-attach resize frames,
/// SIGINT-to-break translation, and RAII restoration after Ctrl-D.
#[cfg(unix)]
#[test]
fn to_erl_pty_mode_resize_interrupt_and_restore_match_otp() {
    use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
    use rustix::process::{Pid, Signal, kill_process};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    use rustix::termios::{
        InputModes, LocalModes, OutputModes, SpecialCodeIndex, Winsize, tcgetattr, tcsetwinsize,
    };
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn write_all(fd: &OwnedFd, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match rustix::io::write(fd, bytes) {
                Ok(0) => panic!("FIFO write made no progress"),
                Ok(count) => bytes = &bytes[count..],
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => panic!("write test endpoint: {error}"),
            }
        }
    }

    fn read_until(fd: &OwnedFd, needle: &[u8], context: &str) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut received = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            match rustix::io::read(fd, &mut buffer) {
                Ok(0) | Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                Ok(count) => {
                    received.extend_from_slice(&buffer[..count]);
                    if received.windows(needle.len()).any(|bytes| bytes == needle) {
                        return received;
                    }
                }
                Err(error) => panic!("read {context}: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {context} {needle:?}; got {received:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let temp = tempfile::TempDir::new().unwrap();
    let base = temp.path().join("erlang.pipe.1");
    let output_path = temp.path().join("erlang.pipe.1.r");
    let input_path = temp.path().join("erlang.pipe.1.w");
    mkfifoat(CWD, &output_path, Mode::RUSR | Mode::WUSR).unwrap();
    mkfifoat(CWD, &input_path, Mode::RUSR | Mode::WUSR).unwrap();
    let server_input = open(
        &input_path,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();

    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave_name = ptsname(&master, Vec::new()).unwrap();
    let slave = open(&slave_name, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()).unwrap();
    let original = tcgetattr(&slave).unwrap();
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();

    let compat = compat_path_symlink_dir();
    let mut child = std::process::Command::new(compat.path().join("to_erl"))
        .arg(&base)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).unwrap();
        bytes
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let server_output = loop {
        match open(
            &output_path,
            OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => break fd,
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => panic!("open fake run_erl output: {error}"),
        }
        assert!(Instant::now() < deadline, "to_erl did not open output FIFO");
        std::thread::sleep(Duration::from_millis(10));
    };

    read_until(&server_input, b"\x1bl", "attach frame");
    write_all(&server_output, b"[run_erl v1-0]\n");
    let negotiation = read_until(
        &server_input,
        b"\x1b_winsize=80,24\x1b\\",
        "initial window-size frame",
    );
    assert!(
        negotiation
            .windows(b"\x1b_version=1\x1b\\".len())
            .any(|bytes| bytes == b"\x1b_version=1\x1b\\"),
        "missing protocol-v1 selection: {negotiation:?}"
    );

    let attached = tcgetattr(&slave).unwrap();
    assert_eq!(
        attached.input_modes,
        InputModes::BRKINT | InputModes::IGNPAR
    );
    let mut expected_output = OutputModes::OPOST;
    #[cfg(any(target_os = "android", target_os = "linux"))]
    expected_output.insert(OutputModes::XTABS);
    assert_eq!(attached.output_modes, expected_output);
    assert_eq!(attached.control_modes, original.control_modes);
    assert_eq!(attached.local_modes, LocalModes::empty());
    assert_eq!(attached.special_codes[SpecialCodeIndex::VMIN], 0);
    assert_eq!(attached.special_codes[SpecialCodeIndex::VTIME], 0);
    assert_eq!(attached.special_codes[SpecialCodeIndex::VINTR], 3);

    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 43,
            ws_col: 132,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    let child_pid = Pid::from_raw(child.id() as i32).unwrap();
    kill_process(child_pid, Signal::WINCH).unwrap();
    read_until(
        &server_input,
        b"\x1b_winsize=132,43\x1b\\",
        "resized window frame",
    );

    kill_process(child_pid, Signal::INT).unwrap();
    read_until(&server_input, b"\x03", "SIGINT break byte");

    write_all(&master, b"\x04");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "to_erl did not detach on Ctrl-D");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "to_erl exited with {status}");
    let restored = tcgetattr(&slave).unwrap();
    assert_eq!(restored.input_modes, original.input_modes);
    assert_eq!(restored.output_modes, original.output_modes);
    assert_eq!(restored.control_modes, original.control_modes);
    assert_eq!(restored.local_modes, original.local_modes);
    assert_eq!(restored.input_speed(), original.input_speed());
    assert_eq!(restored.output_speed(), original.output_speed());
    for index in [
        SpecialCodeIndex::VMIN,
        SpecialCodeIndex::VTIME,
        SpecialCodeIndex::VINTR,
    ] {
        assert_eq!(restored.special_codes[index], original.special_codes[index]);
    }

    drop(server_output);
    drop(server_input);
    let output = stdout_reader.join().unwrap();
    let diagnostic = stderr_reader.join().unwrap();
    assert!(output.is_empty(), "unexpected terminal output: {output:?}");
    assert!(
        diagnostic
            .windows(b"[Break]".len())
            .any(|bytes| bytes == b"[Break]"),
        "SIGINT diagnostic missing: {}",
        String::from_utf8_lossy(&diagnostic)
    );
    assert!(
        diagnostic
            .windows(b"[Quit]".len())
            .any(|bytes| bytes == b"[Quit]"),
        "detach diagnostic missing: {}",
        String::from_utf8_lossy(&diagnostic)
    );
}

/// Drive the standalone OTP command-line shape on both pinned OTP and DREAM:
/// `run_erl -daemon DIR/ LOG/ COMMAND`, followed by `to_erl DIR/`. Both clients
/// must negotiate protocol v1 internally, hide the handshake banner, forward
/// live child output, and detach on Ctrl-D without stopping the child.
#[cfg(unix)]
#[test]
#[ignore = "requires pinned OTP run_erl/to_erl; run as a strict compatibility check"]
fn compatibility_standalone_run_erl_to_erl_matches_otp() {
    use std::io::Write;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    struct Observation {
        output: String,
        diagnostic: String,
    }

    fn drive(run_erl: &std::path::Path, to_erl: &std::path::Path, label: &str) -> Observation {
        let temp = tempfile::TempDir::new().expect("create standalone pipe tempdir");
        let pipe = temp.path().join("pipe");
        let log = temp.path().join("log");
        std::fs::create_dir(&pipe).unwrap();
        std::fs::create_dir(&log).unwrap();
        let pipe_arg = format!("{}/", pipe.display());
        let log_arg = format!("{}/", log.display());

        let launch = std::process::Command::new(run_erl)
            .args([
                "-daemon",
                &pipe_arg,
                &log_arg,
                "sleep 1; printf 'STANDALONE_READY\\n'; sleep 3",
            ])
            .output()
            .unwrap_or_else(|error| panic!("spawn {label} run_erl: {error}"));
        assert!(
            launch.status.success(),
            "{label} run_erl failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&launch.stdout),
            String::from_utf8_lossy(&launch.stderr)
        );

        let output_pipe = pipe.join("erlang.pipe.1.r");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !output_pipe.exists() {
            assert!(
                Instant::now() < deadline,
                "{label} did not create its FIFO pair"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut client = std::process::Command::new(to_erl)
            .arg(&pipe_arg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("spawn {label} to_erl: {error}"));
        let mut input = client.stdin.take().expect("piped to_erl stdin");
        let detach = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            input.write_all(b"\x04").expect("send Ctrl-D to to_erl");
        });
        let attached = client
            .wait_with_output()
            .unwrap_or_else(|error| panic!("wait for {label} to_erl: {error}"));
        detach.join().expect("join detach writer");
        assert!(
            attached.status.success(),
            "{label} to_erl did not exit cleanly"
        );

        let output = String::from_utf8_lossy(&attached.stdout).into_owned();
        let diagnostic = String::from_utf8_lossy(&attached.stderr).into_owned();
        assert!(
            output.contains("STANDALONE_READY"),
            "{label} to_erl did not forward live output:\n{output}\n{diagnostic}"
        );
        assert!(
            !output.contains("[run_erl v1-0]"),
            "{label} to_erl leaked the protocol handshake to the terminal: {output:?}"
        );
        assert!(
            diagnostic.contains("Attaching to") && diagnostic.contains("^D to exit"),
            "{label} to_erl attach diagnostic diverged: {diagnostic:?}"
        );
        Observation { output, diagnostic }
    }

    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let compat = compat_path_symlink_dir();
    let otp = drive(
        &otp_root.join("bin/run_erl"),
        &otp_root.join("bin/to_erl"),
        "OTP",
    );
    let dream = drive(
        &compat.path().join("run_erl"),
        &compat.path().join("to_erl"),
        "DREAM",
    );

    assert_eq!(
        dream.output.contains("STANDALONE_READY"),
        otp.output.contains("STANDALONE_READY")
    );
    assert_eq!(
        dream.diagnostic.contains("[Quit]"),
        otp.diagnostic.contains("[Quit]")
    );
}

#[test]
fn pipe_to_requires_both_directories() {
    dreamvm_cli()
        .args(["iex", "--pipe-to", "only-one"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "--pipe-to requires PIPEDIR and LOGDIR",
        ));
}

#[cfg(unix)]
#[test]
fn pipe_to_rejects_invalid_log_rotation_bounds_before_starting_the_vm() {
    let temp = tempfile::tempdir().unwrap();
    let pipe_dir = temp.path().join("pipe");
    let log_dir = temp.path().join("log");
    dreamvm_cli()
        .arg("iex")
        .arg("--pipe-to")
        .arg(&pipe_dir)
        .arg(&log_dir)
        .env("RUN_ERL_LOG_MAXSIZE", "999")
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "RUN_ERL_LOG_MAXSIZE must be between 1000 and 1073741824",
        ));
    assert!(
        !pipe_dir.exists() && !log_dir.exists(),
        "a refused setting must not create the pipe or log directory"
    );
}

/// Small raw-FIFO client for the standalone `run_erl` tests below. It speaks
/// the `to_erl` protocol directly so a test can attach, stall, or misbehave.
#[cfg(unix)]
mod raw_pipe {
    use rustix::fs::{Mode, OFlags, open};
    use std::os::fd::OwnedFd;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    pub const BUDGET: Duration = Duration::from_secs(15);

    /// A detached `run_erl` session. The supervisor leads its own session and
    /// process group, which the VM shares, so dropping this kills both.
    pub struct Daemon {
        pub pipe: PathBuf,
        pub log: PathBuf,
        supervisor: rustix::process::Pid,
        _temp: tempfile::TempDir,
        _compat: tempfile::TempDir,
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            // The supervisor removes its FIFO pair as it exits, so a missing
            // pair means the group is gone and its id may already be reused.
            if !self.pipe.join("erlang.pipe.1.w").exists() {
                return;
            }
            let _ =
                rustix::process::kill_process_group(self.supervisor, rustix::process::Signal::KILL);
        }
    }

    /// Start `run_erl -daemon PIPE/ LOG/ COMMAND`; it returns once the FIFO
    /// pair and log are ready.
    pub fn start(command: &str) -> Daemon {
        let temp = tempfile::TempDir::new().expect("create run_erl tempdir");
        let pipe = temp.path().join("pipe");
        let log = temp.path().join("log");
        std::fs::create_dir(&pipe).unwrap();
        std::fs::create_dir(&log).unwrap();
        let compat = super::compat_path_symlink_dir();
        let launch = super::support::output_bounded(
            std::process::Command::new(compat.path().join("run_erl"))
                .arg("-daemon")
                .arg(format!("{}/", pipe.display()))
                .arg(format!("{}/", log.display()))
                .arg(command)
                .env("RUN_ERL_LOG_MAXSIZE", "10000000"),
            BUDGET,
        );
        assert!(
            launch.status.success(),
            "run_erl failed: {}",
            String::from_utf8_lossy(&launch.stderr)
        );
        let status = std::fs::read_to_string(log.join("run_erl.log")).unwrap_or_default();
        let supervisor = status
            .split_once("dreamvm pipe supervisor [")
            .and_then(|(_, rest)| rest.split_once(']'))
            .and_then(|(pid, _)| pid.parse().ok())
            .and_then(rustix::process::Pid::from_raw)
            .unwrap_or_else(|| panic!("run_erl.log does not name the supervisor:\n{status}"));
        Daemon {
            pipe,
            log,
            supervisor,
            _temp: temp,
            _compat: compat,
        }
    }

    impl Daemon {
        pub fn input(&self) -> OwnedFd {
            open(
                self.pipe.join("erlang.pipe.1.w"),
                OFlags::WRONLY | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .expect("open run_erl input FIFO")
        }

        pub fn output(&self) -> OwnedFd {
            open(
                self.pipe.join("erlang.pipe.1.r"),
                OFlags::RDONLY | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .expect("open run_erl output FIFO")
        }
    }

    pub fn write_all(fd: &OwnedFd, bytes: &[u8]) {
        assert_eq!(rustix::io::write(fd, bytes), Ok(bytes.len()));
    }

    /// Read until `done` accepts the received bytes. A FIFO also reports
    /// end-of-file before the supervisor first opens its write end, so that
    /// ends the read only when `writer_seen` says the writer was open.
    pub fn read_while(fd: &OwnedFd, writer_seen: bool, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let deadline = Instant::now() + BUDGET;
        let mut received = Vec::new();
        let mut buffer = [0_u8; 65536];
        while !done(&received) {
            match rustix::io::read(fd, &mut buffer) {
                Ok(0) if writer_seen => break,
                Ok(count) if count > 0 => received.extend_from_slice(&buffer[..count]),
                Ok(_) | Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("read run_erl output FIFO: {error}"),
            }
            assert!(Instant::now() < deadline, "run_erl output stalled");
        }
        received
    }

    pub fn wait_for_text(path: &Path, needles: &[&str]) -> String {
        let deadline = Instant::now() + BUDGET;
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if needles.iter().any(|needle| text.contains(needle)) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "{} never contained any of {needles:?}:\n{text}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A process that sends the attach handshake while nobody reads the output
/// FIFO is refused on its own, together with the rest of that write, so its
/// trailing Ctrl-C never interrupts the VM. The next real client still
/// attaches, as with OTP's run_erl.
#[cfg(unix)]
#[test]
fn run_erl_keeps_the_vm_when_an_attach_cannot_open_the_output_fifo() {
    use raw_pipe::*;

    let daemon = start("exec sleep 30");
    let input = daemon.input();
    write_all(&input, b"\x1bl\x03");
    let status = wait_for_text(
        &daemon.log.join("run_erl.log"),
        &["client expected on FIFO", "supervisor failed"],
    );
    assert!(
        status.contains("client expected on FIFO"),
        "the refused attach stopped the supervisor:\n{status}"
    );

    let output = daemon.output();
    write_all(&input, b"\x1bl");
    let banner = read_while(&output, false, |seen| {
        seen.windows(14).any(|window| window == b"[run_erl v1-0]")
    });
    assert!(
        String::from_utf8_lossy(&banner).contains("[run_erl v1-0]"),
        "a later client could not attach: {banner:?}"
    );
}

/// Output queued for a slow client when the VM exits is still delivered
/// within run_erl's post-exit grace period instead of being dropped.
#[cfg(unix)]
#[test]
fn run_erl_delivers_queued_client_output_after_the_vm_exits() {
    use raw_pipe::*;

    let daemon = start("sleep 1; head -c 300000 /dev/zero | tr '\\0' x; echo; echo FINAL_MARKER");
    let output = daemon.output();
    let input = daemon.input();
    write_all(&input, b"\x1bl");
    read_while(&output, false, |seen| {
        seen.windows(14).any(|window| window == b"[run_erl v1-0]")
    });

    // Stop reading until the VM has written everything and exited, so more
    // output is queued than the FIFO holds.
    wait_for_text(&daemon.log.join("erlang.log.1"), &["FINAL_MARKER"]);
    std::thread::sleep(std::time::Duration::from_millis(500));

    let rest = read_while(&output, true, |_| false);
    let text = String::from_utf8_lossy(&rest);
    assert!(
        text.contains("FINAL_MARKER"),
        "queued output was dropped at VM exit; received {} bytes",
        rest.len()
    );
}

/// Differential: DREAM's detached launcher must timestamp its rotating log the
/// way OTP's own `run_erl` does when the `RUN_ERL_LOG_ALIVE_*` environment is
/// set. Both write the alive-format timestamp into the `LOGGING STARTED` banner
/// (run_erl.c:870-885) and an `===== ALIVE <ts>` line once the log has sat idle
/// for `RUN_ERL_LOG_ALIVE_MINUTES` (run_erl.c:592-614). We drive the pinned
/// `run_erl` and DREAM side by side under an identical format
/// (`%Y-%Z` in UTC, where gmtime renders the timezone field as the
/// deterministic `GMT`) and compare the two logs with the instant masked out.
///
/// The alive cadence bottoms out at one minute in OTP, so this waits ~70s; it
/// is `#[ignore]` and runs in the strict compatibility lane.
#[cfg(unix)]
#[test]
#[ignore = "requires the pinned OTP run_erl and waits a full alive minute; run as a strict compatibility check"]
fn compatibility_detached_launcher_heartbeat_matches_run_erl() {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::process::{Pid, Signal, kill_process_group};
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let otp_root = support::otp_root().expect("mise-selected OTP install is required");
    let run_erl = otp_root.join("bin").join("run_erl");
    assert!(run_erl.is_file(), "pinned run_erl missing: {run_erl:?}");

    // A literal `-` between two specifiers proves the format string is threaded
    // verbatim; `%Z` under UTC is the stable `UTC` abbreviation, and `%Y` is the
    // only digit run, so masking `[0-9]+` leaves an identical shape either side.
    let alive_env = [
        ("RUN_ERL_LOG_ALIVE_MINUTES", "1"),
        ("RUN_ERL_LOG_ALIVE_FORMAT", "%Y-%Z"),
        ("RUN_ERL_LOG_ALIVE_IN_UTC", "1"),
    ];

    fn mask_digits(line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let mut in_digits = false;
        for ch in line.chars() {
            if ch.is_ascii_digit() {
                if !in_digits {
                    out.push('N');
                    in_digits = true;
                }
            } else {
                out.push(ch);
                in_digits = false;
            }
        }
        out
    }

    fn marker_line(log: &std::path::Path, needle: &str) -> Option<String> {
        let text = std::fs::read_to_string(log).ok()?;
        text.lines()
            .find(|line| line.contains(needle))
            .map(|line| line.trim_end().to_string())
    }

    let tmp = tempfile::TempDir::new().expect("create heartbeat tempdir");

    // --- OTP run_erl side, supervising a quiet child in its own process group.
    let otp_pipe = tmp.path().join("otp/pipe");
    let otp_log = tmp.path().join("otp/log");
    std::fs::create_dir_all(&otp_pipe).unwrap();
    std::fs::create_dir_all(&otp_log).unwrap();
    let mut otp_command = std::process::Command::new(&run_erl);
    otp_command
        .arg(format!("{}/", otp_pipe.display()))
        .arg(&otp_log)
        .arg("sleep 120")
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for (name, value) in alive_env {
        otp_command.env(name, value);
    }
    let otp_child = otp_command.spawn().expect("spawn OTP run_erl");
    let otp_pgid = Pid::from_raw(otp_child.id() as i32).expect("run_erl pid");
    struct GroupKill(Option<Pid>);
    impl Drop for GroupKill {
        fn drop(&mut self) {
            if let Some(pid) = self.0.take() {
                let _ = kill_process_group(pid, Signal::TERM);
            }
        }
    }
    let mut otp_child = otp_child;
    let _otp_guard = GroupKill(Some(otp_pgid));

    // --- DREAM detached launcher side.
    let dream_root = tmp.path().join("dream");
    let dream_pipe = dream_root.join("pipe");
    let dream_log = dream_root.join("log");
    let dot_iex = dream_root.join("empty.exs");
    std::fs::create_dir_all(&dream_root).unwrap();
    std::fs::write(&dot_iex, "").unwrap();
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream_command = std::process::Command::new(&bin);
    dream_command
        .arg("iex")
        .arg("--pipe-to")
        .arg(&dream_pipe)
        .arg(&dream_log)
        .arg("--dot-iex")
        .arg(&dot_iex)
        .env("HOME", &dream_root);
    for (name, value) in alive_env {
        dream_command.env(name, value);
    }
    let dream_launch = dream_command.output().expect("launch detached DREAM iex");
    assert!(
        dream_launch.status.success(),
        "DREAM --pipe-to failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&dream_launch.stdout),
        String::from_utf8_lossy(&dream_launch.stderr)
    );

    // Halt the detached DREAM VM on the way out: plain bytes on the input FIFO
    // are forwarded to the PTY, so `System.halt/1` reaches IEx with no attach.
    struct HaltDream(std::path::PathBuf);
    impl Drop for HaltDream {
        fn drop(&mut self) {
            if let Ok(input) = open(
                &self.0,
                OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                let _ = rustix::io::write(&input, b"System.halt(0)\n");
            }
        }
    }
    let _dream_guard = HaltDream(dream_pipe.join("erlang.pipe.1.w"));

    let otp_log_file = otp_log.join("erlang.log.1");
    let dream_log_file = dream_log.join("erlang.log.1");

    // The LOGGING STARTED banner is written the instant each log opens, so the
    // format + UTC differential resolves without waiting for the alive period.
    let header_deadline = Instant::now() + Duration::from_secs(30);
    let (otp_header, dream_header) = loop {
        if let (Some(otp), Some(dream)) = (
            marker_line(&otp_log_file, "LOGGING STARTED"),
            marker_line(&dream_log_file, "LOGGING STARTED"),
        ) {
            break (otp, dream);
        }
        assert!(
            Instant::now() < header_deadline,
            "LOGGING STARTED banner did not appear in both logs"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let otp_header = mask_digits(&otp_header);
    let dream_header = mask_digits(&dream_header);
    assert_eq!(
        dream_header, otp_header,
        "header timestamp shape diverged from run_erl"
    );
    assert!(
        otp_header.ends_with("-GMT"),
        "expected the %Y-%Z gmtime format in the banner, got {otp_header:?}"
    );

    // The ALIVE line needs a full idle minute (the OTP floor for the cadence).
    let alive_deadline = Instant::now() + Duration::from_secs(110);
    let (otp_alive, dream_alive) = loop {
        if let (Some(otp), Some(dream)) = (
            marker_line(&otp_log_file, "===== ALIVE "),
            marker_line(&dream_log_file, "===== ALIVE "),
        ) {
            break (otp, dream);
        }
        assert!(
            Instant::now() < alive_deadline,
            "ALIVE heartbeat did not appear in both logs within the idle window\n\
             OTP:\n{}\nDREAM:\n{}",
            std::fs::read_to_string(&otp_log_file).unwrap_or_default(),
            std::fs::read_to_string(&dream_log_file).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let otp_alive = mask_digits(&otp_alive);
    let dream_alive = mask_digits(&dream_alive);
    assert_eq!(
        dream_alive, otp_alive,
        "ALIVE line shape diverged from run_erl"
    );
    assert_eq!(
        otp_alive, "===== ALIVE N-GMT",
        "unexpected run_erl ALIVE line shape"
    );

    let _ = otp_child.kill();
    let _ = otp_child.wait();
}

/// Pin the OTP semantics DREAM's RUN_ERL_DISABLE_FLOWCNTRL handling matches.
/// run_erl (run_erl.c:1096-1113) clears `IXON`/`IXOFF` on the child's terminal
/// when the variable is set; we prove it against the pinned `run_erl` by having
/// it supervise `stty -a`, whose flag dump lands in `erlang.log.1`. DREAM's own
/// launcher child is always the VM, so `stty` cannot be routed through its side
/// -- the DREAM half of this parity is the real-PTY `disable_flow_control` unit
/// test in `pipe_to.rs`, which drives the identical rustix `tcsetattr` calls.
#[cfg(unix)]
#[test]
#[ignore = "requires the pinned OTP run_erl; run as a strict compatibility check"]
fn compatibility_run_erl_disable_flowcntrl_clears_xon_xoff() {
    use std::time::{Duration, Instant};

    let otp_root = support::otp_root().expect("mise-selected OTP install is required");
    let run_erl = otp_root.join("bin").join("run_erl");
    assert!(run_erl.is_file(), "pinned run_erl missing: {run_erl:?}");

    // stty -a prints "-flag" when a flag is off and "flag" when on, as a token
    // delimited by whitespace or ';'. Returns Some(true) when disabled.
    fn flag_disabled(log_text: &str, flag: &str) -> Option<bool> {
        let off = format!("-{flag}");
        for token in log_text.split(|c: char| c.is_whitespace() || c == ';') {
            let token = token.trim();
            if token == flag {
                return Some(false);
            }
            if token == off {
                return Some(true);
            }
        }
        None
    }

    // Drive run_erl with `stty -a` and return whether ixon/ixoff read disabled.
    fn run_and_read(run_erl: &std::path::Path, disable: bool) -> (bool, bool) {
        let tmp = tempfile::TempDir::new().expect("create flowcntrl tempdir");
        let pipe = tmp.path().join("pipe");
        let log = tmp.path().join("log");
        std::fs::create_dir_all(&pipe).unwrap();
        std::fs::create_dir_all(&log).unwrap();
        let mut command = std::process::Command::new(run_erl);
        command
            .arg(format!("{}/", pipe.display()))
            .arg(&log)
            // A short sleep keeps the log open long enough to flush stty's dump.
            .arg("stty -a; sleep 1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if disable {
            command.env("RUN_ERL_DISABLE_FLOWCNTRL", "1");
        } else {
            command.env_remove("RUN_ERL_DISABLE_FLOWCNTRL");
        }
        let mut child = command.spawn().expect("spawn OTP run_erl");

        let log_file = log.join("erlang.log.1");
        let deadline = Instant::now() + Duration::from_secs(30);
        let (ixon, ixoff) = loop {
            let text = std::fs::read_to_string(&log_file).unwrap_or_default();
            if let (Some(ixon), Some(ixoff)) =
                (flag_disabled(&text, "ixon"), flag_disabled(&text, "ixoff"))
            {
                break (ixon, ixoff);
            }
            assert!(
                Instant::now() < deadline,
                "stty flag dump did not appear (disable={disable}):\n{text}"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        let _ = child.kill();
        let _ = child.wait();
        (ixon, ixoff)
    }

    // With the variable set, run_erl clears both flow-control bits.
    let (ixon_off, ixoff_off) = run_and_read(&run_erl, true);
    assert!(ixon_off, "RUN_ERL_DISABLE_FLOWCNTRL must clear IXON");
    assert!(ixoff_off, "RUN_ERL_DISABLE_FLOWCNTRL must clear IXOFF");

    // Without it, the terminal keeps its default XON output flow control.
    let (ixon_off_default, _) = run_and_read(&run_erl, false);
    assert!(
        !ixon_off_default,
        "IXON should stay enabled without RUN_ERL_DISABLE_FLOWCNTRL"
    );
}
