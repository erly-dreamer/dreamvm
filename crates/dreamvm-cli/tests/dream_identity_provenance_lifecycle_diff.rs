//! Identity-provenance lifecycle characterization for ADR 0040.
//!
//! The committed escript runs as real compiled BEAM code under the
//! `mise.toml`-pinned OTP and, once the prerequisite lands, unchanged under
//! DREAM. It covers pid, port, reference, and NEW_FUN_EXT creator behavior for
//! exact-current, stale-incarnation, foreign-node, and oversized exact-current
//! inputs across distribution stop and same-name restart.
//!
//! The report is semantic and deterministic: runtime identities, host names,
//! raw creations, and hashes never enter it. OTP's characterization is active.
//! DREAM replay remains explicitly ignored because DREAM cannot yet represent
//! Internal versus External identity provenance or the required classification
//! and collision behavior. The on-demand distribution owner itself now covers
//! activation, stop/reset, and same-name restart.

mod support;

use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;
use support::{dream_bin, tempfile, tool_bin, toolchain_path};

const PROBE: &str = include_str!("fixtures/identity_provenance_lifecycle.escript");
const EXPECTED_OTP_CAPTURE: &str =
    include_str!("fixtures/identity_provenance_lifecycle_otp29.report");

fn expected_otp_report() -> &'static str {
    EXPECTED_OTP_CAPTURE
        .lines()
        .find_map(|line| line.strip_prefix("REPORT="))
        .expect("committed OTP identity-provenance capture must contain REPORT=")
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
            "{runtime} identity-provenance probe timed out after 25s\nstdout:\n{}\nstderr:\n{}",
            self.stdout, self.stderr
        );
        assert!(
            self.status.success(),
            "{runtime} identity-provenance probe failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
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
                    "identity-provenance coverage requires the mise.toml-pinned \
                     OTP 29.0.1 `erl` on PATH or a valid DREAM_OTP_ROOT; run \
                     `mise install`"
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
            "identity-provenance coverage requires the mise.toml-pinned OTP \
             29.0.1 installation; run `mise install` or set a valid \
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
        "29.0.1",
        "identity-provenance capture requires exact OTP 29.0.1, but {} records {:?}",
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
    let mut child = command.spawn().expect("spawn identity-provenance probe");
    let deadline = Instant::now() + Duration::from_secs(25);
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
                panic!("could not poll identity-provenance probe: {error}");
            }
        }
    }
    let output = child
        .wait_with_output()
        .expect("reap and collect identity-provenance probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        timed_out,
    }
}

fn run_otp(otp_root: &Path, port: u16, script: &Path) -> Run {
    let mut command = Command::new(tool_bin(otp_root, "escript"));
    command
        .arg(script)
        .env("ERL_EPMD_PORT", port.to_string())
        .env("ERL_EPMD_ADDRESS", "127.0.0.1")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root));
    run(command)
}

fn run_dream(otp_root: &Path, port: u16, script: &Path) -> Run {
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
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root))
        .env("RUST_LOG", "off");
    run(command)
}

#[test]
fn pinned_otp_29_identity_provenance_lifecycle_characterization() {
    let otp_root = required_otp_root();
    let port = free_port();
    let _epmd = EpmdGuard::start(&otp_root, port);
    let script = tempfile("identity-provenance-lifecycle", ".escript", PROBE);

    let otp = run_otp(&otp_root, port, &script);
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.report("pinned OTP"),
        expected_otp_report(),
        "pinned OTP identity-provenance behavior drifted; audit supported OTP \
         source and ADR 0040 before changing this capture"
    );
}

#[test]
#[ignore = "DREAM replay requires ADR 0040 Internal/External wrappers, classification, and collision behavior; tracked in docs/plans/rustler-compatibility.md"]
fn dream_identity_provenance_replay_is_blocked_on_adr_0040_lifecycle() {
    let otp_root = required_otp_root();
    let script = tempfile("identity-provenance-lifecycle", ".escript", PROBE);

    let otp_port = free_port();
    let otp = {
        let _epmd = EpmdGuard::start(&otp_root, otp_port);
        run_otp(&otp_root, otp_port, &script)
    };
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.report("pinned OTP"),
        expected_otp_report(),
        "pinned OTP identity-provenance behavior drifted before the pending \
         DREAM replay ran"
    );

    let dream_port = free_port();
    let dream = {
        let _epmd = EpmdGuard::start(&otp_root, dream_port);
        run_dream(&otp_root, dream_port, &script)
    };
    dream.assert_success("DREAM");
    assert_eq!(
        dream.report("DREAM"),
        otp.report("pinned OTP"),
        "DREAM diverges from pinned OTP's identity-provenance semantics across \
         exact-current decode, stop, or same-name restart"
    );
}
