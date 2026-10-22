//! `erly-test-epmd` -- INTERNAL test infrastructure, NOT a caller-facing
//! crate. It has no runtime callers, is `publish = false`, and is
//! excluded from the layer map. Its only callers are `xtask` (the
//! `test-epmd start` / `stop` subcommands and the `preflight` bracket) and
//! `erly-otp-harness` (the `SHARED_EPMD` port-file handshake).
//!
//! ## What it is
//!
//! The workspace EPMD coordinator. It owns ONE `epmd -daemon` for a whole
//! `xtask preflight` run so the realotp test binaries share it instead of
//! each spawning (and leaking) their own.
//!
//! ## Why it exists
//!
//! Each test binary otherwise spawns its own `epmd -daemon` via the
//! per-binary `SHARED_EPMD` static in `erly-otp-harness`. Rust does not run
//! `Drop` on statics at process exit, and `epmd -daemon` double-forks and
//! reparents to init, so those daemons LEAK -- thousands accumulate across
//! runs and exhaust the cgroup pid budget, surfacing as `EAGAIN` preflight
//! flakiness. One coordinator daemon with an explicit start/stop lifecycle
//! collapses the per-run spawn count from `O(M binaries)` to `O(1)` and
//! never leaks, because the lifecycle is explicit rather than
//! RAII-through-a-static.
//!
//! ## The handshake
//!
//! [`start`] spawns one `epmd -daemon` on a fresh ephemeral port (with
//! bind-race retries), probes it for liveness, then writes the port to the
//! coordinator port file at [`port_file_path`]. [`stop`] reads that file,
//! kills the daemon via `epmd -kill`, and removes the file.
//! `erly-otp-harness` reads the port via [`read_port_file`] before spawning
//! its own daemon; on ANY failure (file absent, unreadable, malformed, or
//! the port unreachable) it falls back to spawning its own daemon, so a
//! broken or absent coordinator degrades every test to the pre-coordinator
//! behaviour. Plain `cargo test` (no coordinator, no port file) always
//! spawns-own.
//!
//! The port-file path is resolved here so `xtask` and `erly-otp-harness`
//! share one source of truth and cannot drift.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

/// Basename of the coordinator port file, under the resolved target dir.
pub const PORT_FILE_NAME: &str = "erly-test-epmd.port";

/// Bind-race retry budget, mirroring `erly_otp_harness`'s
/// `EPMD_START_RETRIES`: a fresh ephemeral port each attempt.
const EPMD_START_RETRIES: u32 = 5;

/// Operational failure of the coordinator. Callers log or downgrade
/// these; the `io::Error` source is preserved (not stringified) so the
/// chain survives.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// `mise exec -- epmd ...` could not be spawned (e.g. `mise` or `epmd`
    /// absent from `PATH`).
    Spawn(std::io::Error),
    /// `epmd` spawned but never bound a listening socket within the probe
    /// budget across every retry.
    NoBind {
        /// Number of spawn+probe attempts made.
        attempts: u32,
    },
    /// A filesystem error touching the port file or its parent directory.
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Spawn(e) => write!(f, "spawning `mise exec -- epmd`: {e}"),
            Error::NoBind { attempts } => write!(
                f,
                "epmd did not bind a coordinator port after {attempts} attempt(s)"
            ),
            Error::Io(e) => write!(f, "coordinator port-file I/O: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Spawn(e) | Error::Io(e) => Some(e),
            Error::NoBind { .. } => None,
        }
    }
}

/// Absolute path to the coordinator port file.
///
/// Resolved so every process agrees on one file regardless of its working
/// directory: an absolute `CARGO_TARGET_DIR` if set, otherwise
/// `<workspace-root>/target`, joined with [`PORT_FILE_NAME`]. The
/// workspace root is derived from this crate's `CARGO_MANIFEST_DIR` at
/// compile time (`<workspace>/crates/erly-test-epmd`), so the path does
/// not depend on the caller's cwd -- important because `nextest` spawns
/// test binaries with a package-scoped cwd. A relative `CARGO_TARGET_DIR`
/// is ignored in favour of the workspace path so two processes cannot
/// diverge on differing cwds.
pub fn port_file_path() -> PathBuf {
    port_file_path_for_target(std::env::var_os("CARGO_TARGET_DIR").as_deref())
}

fn port_file_path_for_target(target: Option<&std::ffi::OsStr>) -> PathBuf {
    let target_dir = match target {
        Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
        _ => workspace_root().join("target"),
    };
    target_dir.join(PORT_FILE_NAME)
}

/// `<workspace-root>` from this crate's compile-time manifest dir.
fn workspace_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = <workspace>/crates/erly-test-epmd
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Read + parse the coordinator port file at [`port_file_path`].
///
/// Returns `None` on every failure mode -- absent, unreadable, malformed,
/// or a zero port. Does NOT probe liveness: the caller decides how to
/// verify the daemon is actually up (`erly-otp-harness` reuses its richer
/// `port_please` probe). See [`read_port_file_at`] for the injectable-path
/// form used in tests.
pub fn read_port_file() -> Option<u16> {
    read_port_file_at(&port_file_path())
}

/// [`read_port_file`] against an explicit path (unit-testable without a
/// live EPMD or the real target directory).
pub fn read_port_file_at(path: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(path).ok()?;
    let port: u16 = text.trim().parse().ok()?;
    (port != 0).then_some(port)
}

/// Build a `Command` that runs `epmd` under the mise-pinned OTP.
///
/// The realotp test stage runs under `mise exec -- cargo nextest` with
/// `ERLY_OTP_VERSION` removed, so it uses the mise.toml default OTP; the
/// coordinator matches by invoking `mise exec -- epmd`. EPMD's wire
/// protocol is stable across OTP versions, so the exact version does not
/// affect the handshake, but routing through mise keeps one toolchain
/// source of truth.
fn epmd_command() -> Command {
    let mut cmd = Command::new("mise");
    cmd.arg("exec").arg("--").arg("epmd");
    cmd
}

/// Spawn one coordinator `epmd`, probe it, write the port file. Returns
/// the chosen port on success.
///
/// Tries a small fixed number of times, each on a fresh ephemeral port,
/// to survive a bind race with another local process. Callers that
/// must not fail on a missing toolchain (preflight) should downgrade the
/// error to a warning and let the test binaries fall back to spawn-own.
pub fn start() -> Result<u16, Error> {
    let path = port_file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(Error::Io)?;
    }

    for _ in 0..EPMD_START_RETRIES {
        let port = match free_port() {
            Ok(p) => p,
            Err(_) => continue,
        };
        // `-relaxed_command_check` lets the `epmd -port P -kill` in `stop`
        // succeed even while nodes are still registered. `-daemon`
        // double-forks; the launcher we spawn exits immediately after
        // daemonising, so its exit status cannot report a bind failure --
        // we probe for liveness instead.
        match epmd_command()
            .arg("-relaxed_command_check")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(_) => continue,
            // A spawn error (mise / epmd absent) recurs on retry; fail fast.
            Err(e) => return Err(Error::Spawn(e)),
        }
        if probe_epmd_listening(port) {
            std::fs::write(&path, port.to_string()).map_err(Error::Io)?;
            return Ok(port);
        }
        // Best-effort cleanup of a daemon that spawned but failed to bind.
        let _ = kill_epmd(port);
    }

    Err(Error::NoBind {
        attempts: EPMD_START_RETRIES,
    })
}

/// Read the port file, kill the coordinator daemon, remove the file.
///
/// Idempotent and tolerant: an absent file is a no-op; a malformed file is
/// skipped for the kill but still removed so a later run cannot read a
/// stale port.
pub fn stop() -> Result<(), Error> {
    let path = port_file_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::Io(e)),
    };
    if let Some(port) = text.trim().parse::<u16>().ok().filter(|p| *p != 0) {
        let _ = kill_epmd(port);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// `epmd -port P -kill`. Errors are the caller's to ignore (best-effort).
fn kill_epmd(port: u16) -> std::io::Result<ExitStatus> {
    epmd_command()
        .arg("-port")
        .arg(port.to_string())
        .arg("-kill")
        .status()
}

/// Probe that an epmd is accepting TCP connections on `port`.
///
/// A plain connect is enough: epmd binds its listen socket only once it is
/// ready to answer `port_please` queries, so a successful connect within
/// the budget means the daemon is up. Retries for ~500 ms to cover the
/// double-fork startup window. Dependency-free on purpose.
fn probe_epmd_listening(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A free localhost TCP port. The kernel assigns it via a bind to port 0;
/// the listener is dropped immediately, leaving a small race the retry
/// loop in [`start`] absorbs.
fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_file_path_is_absolute_and_named() {
        let path = port_file_path();
        assert!(
            path.is_absolute(),
            "port-file path must be absolute so every process agrees \
             regardless of cwd: {path:?}"
        );
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some(PORT_FILE_NAME)
        );
    }

    #[test]
    fn port_file_path_defaults_to_workspace_target() {
        assert_eq!(
            port_file_path_for_target(None),
            workspace_root().join("target").join(PORT_FILE_NAME)
        );
    }

    #[test]
    fn port_file_path_ignores_relative_target() {
        assert_eq!(
            port_file_path_for_target(Some(Path::new("custom-target").as_os_str())),
            workspace_root().join("target").join(PORT_FILE_NAME)
        );
    }

    #[test]
    fn port_file_path_uses_absolute_target() {
        let target = workspace_root().join("custom-target");
        assert!(target.is_absolute());
        assert_eq!(
            port_file_path_for_target(Some(target.as_os_str())),
            target.join(PORT_FILE_NAME)
        );
    }

    #[test]
    fn read_absent_file_is_none() {
        let path = std::env::temp_dir().join("erly-test-epmd-absent-xyzzy.port");
        let _ = std::fs::remove_file(&path);
        assert_eq!(read_port_file_at(&path), None);
    }

    #[test]
    fn read_malformed_file_is_none() {
        let dir = tmpdir();
        let path = dir.join("bad.port");
        std::fs::write(&path, "not-a-port\n").unwrap();
        assert_eq!(read_port_file_at(&path), None);
    }

    #[test]
    fn read_zero_port_is_none() {
        let dir = tmpdir();
        let path = dir.join("zero.port");
        std::fs::write(&path, "0\n").unwrap();
        assert_eq!(read_port_file_at(&path), None);
    }

    #[test]
    fn write_then_read_round_trips() {
        // Mirror exactly what `start` writes: the port as a bare integer.
        let dir = tmpdir();
        let path = dir.join("good.port");
        std::fs::write(&path, 40413u16.to_string()).unwrap();
        assert_eq!(read_port_file_at(&path), Some(40413));
    }

    #[test]
    fn read_tolerates_surrounding_whitespace() {
        let dir = tmpdir();
        let path = dir.join("ws.port");
        std::fs::write(&path, "  40413  \n").unwrap();
        assert_eq!(read_port_file_at(&path), Some(40413));
    }

    #[test]
    fn free_port_is_nonzero() {
        assert_ne!(free_port().expect("localhost bind must succeed"), 0);
    }

    /// A unique temp dir under the system temp root (no external crate).
    fn tmpdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "erly-test-epmd-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }
}
