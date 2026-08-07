//! Mutable internal-identity ordering characterization for ADR 0040.
//!
//! The committed source is compiled once by the `mise.toml`-pinned OTP into a
//! BEAM-bodied escript, then that exact real BEAM artifact runs unchanged under
//! OTP and DREAM. This keeps compiler performance outside an identity/Mnesia
//! differential while giving both runtimes byte-identical executable input.
//! The probe constructs the same flat maps and ETS `ordered_set` tables,
//! arbitrary-term `global` names, and isolated RAM Mnesia `ordered_set` tables
//! before distribution activation, then observes them through activation,
//! stop, and same-name restart. Raw runtime pids, registry owners, node names,
//! and node creations never enter the report.
//!
//! The OTP characterization and unchanged aggregate replay are both active.
//! DREAM's dynamic distribution owner, flat-map logical view, and ETS
//! topology-preserving ordered set also retain focused lifecycle coverage.

mod support;

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;
use support::{dream_bin, tempdir, tempfile, tool_bin, toolchain_path};

const PROBE: &str = include_str!("fixtures/identity_order_lifecycle.escript");

const COMPILE_PROBE: &str = r#"
Source = os:getenv("DREAM_IDENTITY_SOURCE_ESCRIPT"),
Target = os:getenv("DREAM_IDENTITY_BEAM_ESCRIPT"),
{ok, Sections} = escript:extract(Source, [compile_source]),
{source, Beam} = lists:keyfind(source, 1, Sections),
ok = escript:create(Target, [shebang, comment, {beam, Beam}]),
halt(0).
"#;

// Captured live from OTP 29.0.5 by the active characterization below. The
// projection contains no pid text, registry-owner pid, host name, or raw
// creation, so any change is a real supported-OTP behavior change rather than
// runtime noise.
const EXPECTED_OTP_CAPTURE: &str = include_str!("fixtures/identity_order_lifecycle_otp29.report");

fn expected_otp_report() -> &'static str {
    EXPECTED_OTP_CAPTURE
        .lines()
        .find_map(|line| line.strip_prefix("REPORT="))
        .expect("committed OTP identity-order capture must contain REPORT=")
}

struct EpmdGuard {
    child: Child,
}

impl EpmdGuard {
    fn start(otp_root: &Path, port: u16) -> Self {
        let mut child = Command::new(tool_bin(otp_root, "epmd"))
            .env("ERL_EPMD_PORT", port.to_string())
            .env("ERL_EPMD_ADDRESS", "127.0.0.1")
            .env_remove("ERL_FLAGS")
            .env_remove("ERL_AFLAGS")
            .env_remove("ERL_ZFLAGS")
            .args(["-address", "127.0.0.1", "-port", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start private pinned-OTP epmd");

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("private epmd exited before listening: {status}");
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("could not poll private epmd startup: {error}");
                }
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let status = child.wait();
                panic!(
                    "private epmd did not listen on 127.0.0.1:{port}; \
                     killed child with status {status:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        Self { child }
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl Run {
    fn report(&self, runtime: &str) -> &str {
        self.stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("REPORT="))
            .unwrap_or_else(|| {
                panic!(
                    "{runtime} emitted no REPORT= line\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
                    self.status, self.stdout, self.stderr
                )
            })
    }

    fn assert_success(&self, runtime: &str) {
        assert!(
            !self.timed_out,
            "{runtime} identity-order probe timed out after 30s\nstdout:\n{}\nstderr:\n{}",
            self.stdout, self.stderr
        );
        assert!(
            self.status.success(),
            "{runtime} identity-order probe failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            self.status,
            self.stdout,
            self.stderr
        );
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind private epmd port probe")
        .local_addr()
        .expect("read private epmd port")
        .port()
}

fn required_otp_root() -> PathBuf {
    let installation = if let Some(root) = std::env::var_os("DREAM_OTP_ROOT") {
        OtpInstallation::from_root(root)
    } else {
        let erl = std::env::var_os("PATH")
            .and_then(|path| {
                std::env::split_paths(&path)
                    .map(|directory| directory.join("erl"))
                    .find(|candidate| candidate.is_file())
            })
            .unwrap_or_else(|| {
                panic!(
                    "mutable-identity ordering coverage requires the \
                     mise.toml-pinned OTP 29.0.5 `erl` on PATH or a valid \
                     DREAM_OTP_ROOT; run `mise install`"
                )
            });
        let mut command = Command::new(erl);
        command
            .args([
                "-noshell",
                "-eval",
                "io:put_chars(code:root_dir()), halt().",
            ])
            .env("ERL_EPMD_ADDRESS", "127.0.0.1")
            .env_remove("ERL_FLAGS")
            .env_remove("ERL_AFLAGS")
            .env_remove("ERL_ZFLAGS")
            .env("LANG", "C.UTF-8");
        let discovery = run(command);
        discovery.assert_success("OTP root discovery");
        let root = discovery.stdout.trim();
        assert!(
            !root.is_empty(),
            "OTP root discovery returned an empty path\nstderr:\n{}",
            discovery.stderr
        );
        OtpInstallation::from_root(root)
    }
    .unwrap_or_else(|error| {
        panic!(
            "mutable-identity ordering coverage requires the mise.toml-pinned \
             OTP 29.0.5 installation; run `mise install` or set a valid \
             DREAM_OTP_ROOT: {error}"
        )
    });

    for executable in ["erl", "escript", "epmd"] {
        installation
            .executable(executable)
            .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    }
    installation
        .ebin_dirs()
        .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));

    let release_marker = installation.root().join("releases/29/OTP_VERSION");
    let release = std::fs::read_to_string(&release_marker).unwrap_or_else(|error| {
        panic!(
            "selected OTP installation has no readable 29/OTP_VERSION marker at {}: {error}",
            release_marker.display()
        )
    });
    assert_eq!(
        release.trim(),
        "29.0.5",
        "identity-order capture requires exact OTP 29.0.5, but {} records {:?}",
        release_marker.display(),
        release.trim()
    );

    installation.root().to_path_buf()
}

fn run(mut command: Command) -> Run {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn identity-order probe");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("could not poll identity-order probe: {error}");
            }
        }
    }
    let output = child
        .wait_with_output()
        .expect("reap and collect identity-order probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        timed_out,
    }
}

fn run_otp(otp_root: &Path, port: u16, script: &Path, mnesia_dir: &Path) -> Run {
    let mut command = Command::new(tool_bin(otp_root, "escript"));
    command
        .arg(script)
        .env("ERL_EPMD_PORT", port.to_string())
        .env("ERL_EPMD_ADDRESS", "127.0.0.1")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("DREAM_IDENTITY_MNESIA_DIR", mnesia_dir)
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root));
    run(command)
}

fn run_dream(otp_root: &Path, port: u16, script: &Path, mnesia_dir: &Path) -> Run {
    let mut command = Command::new(dream_bin());
    command
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("ERL_EPMD_PORT", port.to_string())
        .env("ERL_EPMD_ADDRESS", "127.0.0.1")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("DREAM_IDENTITY_MNESIA_DIR", mnesia_dir)
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root))
        .env("RUST_LOG", "off");
    run(command)
}

fn compile_probe(otp_root: &Path, source: &Path, target: &Path) {
    let mut command = Command::new(tool_bin(otp_root, "erl"));
    command
        .args(["-noshell", "-eval", COMPILE_PROBE])
        .env("DREAM_IDENTITY_SOURCE_ESCRIPT", source)
        .env("DREAM_IDENTITY_BEAM_ESCRIPT", target)
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root));
    let compilation = run(command);
    compilation.assert_success("pinned OTP identity-order fixture compilation");
    assert!(
        target.is_file(),
        "pinned OTP fixture compilation produced no BEAM-bodied escript at {}",
        target.display()
    );
}

#[test]
fn pinned_otp_29_mutable_identity_ordering_characterization() {
    let otp_root = required_otp_root();
    let port = free_port();
    let _epmd = EpmdGuard::start(&otp_root, port);
    let source = tempfile("identity-order-lifecycle-source", ".escript", PROBE);
    let script_dir = tempdir("identity-order-compiled-otp");
    let script = script_dir.join("identity-order-lifecycle.beam.escript");
    compile_probe(&otp_root, &source, &script);
    let mnesia_dir = tempdir("identity-order-mnesia-otp");

    let otp = run_otp(&otp_root, port, &script, &mnesia_dir);
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.report("pinned OTP"),
        expected_otp_report(),
        "pinned OTP mutable-identity collection behavior drifted; audit the \
         supported OTP source and ADR 0040 before changing this capture"
    );
}

#[test]
fn dream_identity_ordering_aggregate_replay_requires_global_and_mnesia_support() {
    let otp_root = required_otp_root();
    let source = tempfile("identity-order-lifecycle-source", ".escript", PROBE);
    let script_dir = tempdir("identity-order-compiled-replay");
    let script = script_dir.join("identity-order-lifecycle.beam.escript");
    compile_probe(&otp_root, &source, &script);

    // Give each runtime an empty private EPMD incarnation so neither run's
    // allocation counter or registrations can influence the other.
    let otp_port = free_port();
    let otp = {
        let _epmd = EpmdGuard::start(&otp_root, otp_port);
        let mnesia_dir = tempdir("identity-order-mnesia-otp-replay");
        run_otp(&otp_root, otp_port, &script, &mnesia_dir)
    };
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.report("pinned OTP"),
        expected_otp_report(),
        "pinned OTP mutable-identity collection behavior drifted before the \
         pending DREAM differential ran"
    );

    // Dynamic start is now covered independently. This unchanged fixture goes
    // further through stop, visible-identity reset, same-name restart, and the
    // collection observations governed by ADR 0040. Keep the success and final
    // equality assertions strict so implementing that lifecycle advances this
    // same replay instead of accepting an intermediate failure.
    let dream_port = free_port();
    let dream = {
        let _epmd = EpmdGuard::start(&otp_root, dream_port);
        let mnesia_dir = tempdir("identity-order-mnesia-dream-replay");
        run_dream(&otp_root, dream_port, &script, &mnesia_dir)
    };
    dream.assert_success("DREAM");

    assert_eq!(
        dream.report("DREAM"),
        otp.report("pinned OTP"),
        "DREAM diverges from pinned OTP's mutable internal-identity ordering \
         across distribution activation, stop, or restart"
    );
}
