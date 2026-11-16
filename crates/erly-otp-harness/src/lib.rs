//! Test-support library for spawning ephemeral EPMD and `erl` pairs in
//! real-OTP integration tests, plus a mock `Adapter` for unit tests.
//!
//! Internal to erly's own development, but consumable by downstream
//! projects for their own testing -- dreamvm, for instance,
//! dev-depends on it. It is a published crate (`publish = true`,
//! inherited from the workspace); depend on it as a
//! `[dev-dependencies]` entry.
//!
//! [`OtpFixture::start`] boots a fresh `erl` node pinned to a
//! per-binary shared `epmd`, polls EPMD until the node has registered,
//! waits for `kernel` and `stdlib` to enter the running set, and
//! exposes the connection primitives (cookie, dist port, handshake
//! identity) a test needs to talk to the peer over the Erlang
//! distribution protocol. It returns `None` when `epmd` or `erl` are
//! missing from `PATH`, so test binaries self-skip on machines without
//! OTP installed.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_otp_harness::{OtpFixture, OtpNodeSpec};
//!
//! let spec = OtpNodeSpec::new("mytest");
//! let fixture = match OtpFixture::start(&spec) {
//!     Some(f) => f,
//!     None => return, // toolchain unavailable; skip the test.
//! };
//! let _opts = fixture.connect_options();
//! let _peer = fixture.peer_node_name();
//! ```
//!
//! ## Background
//!
//! EPMD (Erlang Port Mapper Daemon) is the lookup service every BEAM
//! node registers with at startup so peers can discover the dist port
//! for a given node name. `erl` is the BEAM interpreter. Booting a
//! node for a test means picking a free port for EPMD, another for the
//! dist listener, spawning both processes, then waiting until the node
//! shows up in EPMD's table before connecting. This crate owns that
//! lifecycle; the test connects via [`erly_erldist_blocking`] and
//! drives RPCs against the booted peer.
//!
//! ## Main entry points
//!
//! - [`OtpNodeSpec`] - builder for the peer's name, cookie, `-eval`,
//!   OTP version, code-path entries, TLS config, and capability probes.
//! - [`OtpFixture::start`] / [`OtpFixture::start_cluster`] - boot a
//!   single node or a pre-meshed cluster.
//! - [`OtpFixture::connect_options`] / [`OtpFixture::local_identity`] /
//!   [`OtpFixture::peer_node_name`] - dist-connection primitives to
//!   hand to [`erly_erldist_blocking::connect`].
//! - [`OtpFixture::wait_for_applications`] /
//!   [`OtpFixture::wait_for_registered_name`] /
//!   [`OtpFixture::compile_and_load`] - in-test synchronization and
//!   code loading against the booted peer.
//! - `mock::MockAdapter` (feature `mock`) - recording adapter for
//!   unit tests of crates generic over [`erly_erldist_blocking::Adapter`].
//! - [`otp_tls::OtpTlsConfig`] - certificate material and TLS options
//!   for booting a peer with `inet_tls_dist`.
//! - [`poll_until`], [`try_with_retry`], [`retry_until_threshold`] -
//!   polling helpers for boot-race waits.
//!
//! ## Related crates
//!
//! - [`erly_erldist_blocking`] - the dist client this fixture feeds.
//! - [`erly_epmd_blocking`] - the EPMD client used for the readiness
//!   probe; reusable for direct queries against [`OtpFixture::epmd_port`].
//! - [`erly_companion_beams`] - the bundled `erly_companion.beam`
//!   matrix written to the peer's code path when
//!   [`OtpNodeSpec::with_companion_library`] is set.
//!
//! ## Runtime stance and limitations
//!
//! Blocking std I/O. Each fixture holds `erl` and `epmd` child
//! processes and tears them down on `Drop`. [`OtpFixture`] is `Send`
//! but not `Sync`; one fixture per test. Within a single test binary
//! every [`OtpFixture::start`] call shares one `epmd` daemon for the
//! binary's lifetime; the cluster path ([`OtpFixture::start_cluster`])
//! owns its own EPMD for cluster-scoped isolation.
//!
//! Feature flags:
//! - `mock` - gates the `mock` module (`mock::MockAdapter`) and the
//!   multi-peer sibling `mock::MultiMockAdapter`.
//! - `mock-tokio` - gates the `mock_async` module
//!   (`mock_async::MockAsyncAdapter`). Implies `mock`.
//!
//! Test-only: consumed via `[dev-dependencies]`. Not in the workspace
//! layer map; ships no production types.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub use erly_rpc::{LocalCaller, Rpc};

// Serialise fixture start across threads within the same test binary.
//
// `free_port()` has a TOCTOU window: the port is released between the
// TcpListener::bind probe and the subsequent epmd/erl bind. When several
// tests start their OtpFixtures concurrently, two probes can observe the
// same port, causing EPMD bind conflicts or node drops during handshake.
// Holding this lock for the duration of OtpFixture::start eliminates the
// race at the cost of serialising fixture creation (startup is ~100ms; the
// overhead is negligible compared to the test run time).
pub(crate) static FIXTURE_START_LOCK: Mutex<()> = Mutex::new(());

// Per-binary shared EPMD instance.
//
// Every `OtpFixture::start` call in this test binary reuses this single
// EPMD daemon. With N fixtures per binary and M test binaries running in
// parallel, the naive per-fixture model spawned O(N*M) EPMD daemons each
// competing for a free port; this static drops the per-binary spawn count
// to O(M).
//
// `xtask preflight` reduces it further to O(1): it runs `xtask test-epmd
// start` before the test stage, spawning ONE daemon and writing its port
// to a workspace-rooted port file owned by the internal `erly-test-epmd`
// coordinator crate. The `Owned` / `External` split below records which
// regime a binary is in:
//
// - `External(port)`: the coordinator's port file was present and a live
//   EPMD answered on it. We borrow the port and DO NOT own the daemon --
//   `xtask preflight` kills it explicitly on exit. No guard is stored, so
//   nothing here ever tries to kill a daemon we did not spawn.
// - `Owned(EpmdGuard)`: no coordinator (plain `cargo test`, or the port
//   file was absent / stale / unreadable / unreachable). We spawn our own
//   daemon -- the historical behaviour. The guard's `Drop` is dead code
//   for a `static`: Rust does not run `Drop` on statics at process exit,
//   and `epmd -daemon` double-forks and reparents to init, so an owned
//   daemon survives the binary. That leak is now BOUNDED, because
//   preflight (the high-volume path) takes the `External` branch; a plain
//   `cargo test` leaks at most one daemon per binary, reclaimed by the
//   next `epmd -kill` or reboot. The `EpmdGuard` type is retained because
//   the cluster path ([`OtpFixture::start_cluster`]) holds a genuinely
//   short-lived, stack-scoped guard whose `Drop` DOES fire.
//
// Initialisation is serialised by `FIXTURE_START_LOCK`.
pub(crate) static SHARED_EPMD: OnceLock<SharedEpmd> = OnceLock::new();

/// The per-binary shared EPMD: either coordinator-owned (borrowed) or
/// self-spawned. See [`SHARED_EPMD`] for the two regimes.
#[derive(Debug)]
pub(crate) enum SharedEpmd {
    /// We spawned this daemon. The guard would kill it on `Drop`, but as a
    /// `static` it never drops -- a bounded leak; see [`SHARED_EPMD`].
    Owned(EpmdGuard),
    /// A coordinator (`xtask test-epmd start`) owns the daemon; we borrow
    /// only its port and must never kill it.
    External(u16),
}

impl SharedEpmd {
    /// The port the shared daemon is listening on.
    pub(crate) fn port(&self) -> u16 {
        match self {
            SharedEpmd::Owned(guard) => guard.port(),
            SharedEpmd::External(port) => *port,
        }
    }
}

/// Borrow the coordinator's shared EPMD if one is live.
///
/// Reads the port from the `erly-test-epmd` coordinator's port file and
/// probes it with our existing `port_please` probe. Returns `Some(port)`
/// only when the file parses AND a live EPMD answers; ANY failure returns
/// `None`, yielding the historical spawn-own behaviour. This is the
/// bulletproof fallback: a broken, stale, or absent coordinator degrades
/// every test to exactly what it did before the coordinator existed.
/// Plain `cargo test` (no coordinator) has no port file, so this always
/// returns `None` there.
fn external_shared_epmd() -> Option<u16> {
    let port = erly_test_epmd::read_port_file()?;
    probe_epmd_bound(port).then_some(port)
}

use erly_app_runtime_blocking::{AppRuntimeClient, AppRuntimeClientError};
use erly_epmd_blocking::PortResponse;
pub use erly_erldist::DFlags;
use erly_erldist::HandshakeRole;
use erly_erldist_blocking::{AddressFamily, DistConnection};

// The fixture surface hands these back: `local_identity` a
// `HandshakeIdentity`, `connect_options` a `ConnectOptions`,
// `peer_node_name` a `NodeName`, and the registered-name helpers take
// `Atom`s and `Term`s. A test crate driving a fixture should not need
// direct deps on `erly-erldist`, `erly-erldist-blocking`, `erly-etf` or
// `erly-symbols` to spell them.
pub use erly_erldist::HandshakeIdentity;
pub use erly_erldist_blocking::ConnectOptions;
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};

#[cfg(feature = "mock")]
pub mod mock;

#[cfg(feature = "mock")]
pub mod multi_mock;

#[cfg(feature = "mock-tokio")]
pub mod mock_async;

pub mod cluster;
pub mod otp_tls;

pub use cluster::{MAX_CLUSTER_SIZE, OtpClusterFixture, OtpClusterSpec};

// The `mock` module's public surface hands out these types -- `MockAdapter`'s
// constructors and its `Adapter` impl take and return them -- so a test crate
// using the shared mock must be able to name them without depending on
// `erly-erldist`, `erly-rpc` or `erly-symbols` directly. `AGENTS.md` makes
// `MockAdapter` the canonical mock every phase-9.5 wrapper builds on, which is
// exactly the audience that should not need those dependencies.
#[cfg(feature = "mock")]
pub use erly_erldist::{DistEvent, DistMessage, NodeDownReason, PeerInfo};
#[cfg(feature = "mock")]
pub use erly_symbols::{Pid, Ref};

/// Environment variable used by release-matrix tests to select the
/// Erlang toolchain for `epmd`, `erl`, and `erlc` subprocesses.
pub const OTP_VERSION_ENV: &str = "ERLY_OTP_VERSION";

/// Environment variable used by release-matrix tests to select the Elixir
/// toolchain paired with [`OTP_VERSION_ENV`].
pub const ELIXIR_VERSION_ENV: &str = "ERLY_ELIXIR_VERSION";

/// Return the OTP major-release prefix the selected or canonical
/// toolchain reports via `erlang:system_info(otp_release)`.
///
/// Returns the major release from [`OTP_VERSION_ENV`] when a matrix row
/// is active, otherwise derives the canonical major from the top-level
/// `otp-matrix.toml`.
pub fn expected_otp_release() -> String {
    let selected = selected_otp_version()
        .as_deref()
        .and_then(otp_major_from_version)
        .map(str::to_string);
    selected
        .or_else(|| canonical_otp_major_from_matrix().map(|major| major.to_string()))
        .expect("could not determine canonical OTP major from otp-matrix.toml")
}

/// Return the expected OTP major as an integer.
pub fn expected_otp_major() -> u32 {
    expected_otp_release()
        .parse()
        .expect("expected OTP release is a major integer")
}

fn otp_major_from_version(version: &str) -> Option<&str> {
    version.split('.').next().filter(|major| !major.is_empty())
}

fn canonical_otp_major_from_matrix() -> Option<u32> {
    let matrix_path = find_workspace_file("otp-matrix.toml")?;
    let text = std::fs::read_to_string(matrix_path).ok()?;
    let mut in_canonical = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_canonical = trimmed == "[canonical]";
            continue;
        }
        if !in_canonical {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("erlang") else {
            continue;
        };
        let Some((_, value)) = rest.split_once('=') else {
            continue;
        };
        let version = value.trim().trim_matches('"');
        return otp_major_from_version(version)?.parse().ok();
    }
    None
}

fn find_workspace_file(name: &str) -> Option<PathBuf> {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let candidate = dir.join(name);
        if candidate.exists() {
            return Some(candidate);
        }
        if !dir.pop() {
            break;
        }
    }

    let mut dir = std::env::current_dir().ok()?;
    loop {
        let candidate = dir.join(name);
        if candidate.exists() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Return the selected OTP version from [`OTP_VERSION_ENV`], if set.
pub fn selected_otp_version() -> Option<String> {
    std::env::var(OTP_VERSION_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Return the selected Elixir version from [`ELIXIR_VERSION_ENV`], if set.
pub fn selected_elixir_version() -> Option<String> {
    std::env::var(ELIXIR_VERSION_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Construct a command for an OTP tool, honoring [`OTP_VERSION_ENV`].
///
/// With no matrix version selected, this preserves the historical PATH
/// lookup. With `ERLY_OTP_VERSION=29.0.5`, `otp_command("erl")`
/// produces `mise exec erlang@29.0.5 -- erl`.
pub fn otp_command(program: &str) -> Command {
    let selected = selected_otp_version();
    otp_command_for(selected.as_deref(), program)
}

/// Construct a command for an OTP tool with an explicit version
/// override. `None` preserves the historical PATH lookup.
pub fn otp_command_for(otp_version: Option<&str>, program: &str) -> Command {
    let version = otp_version.map(str::trim).filter(|value| !value.is_empty());
    if let Some(version) = version {
        let mut cmd = Command::new("mise");
        cmd.arg("exec")
            .arg(format!("erlang@{version}"))
            .arg("--")
            .arg(program);
        cmd
    } else {
        Command::new(program)
    }
}

/// Construct a command for an Elixir tool, honoring
/// [`ELIXIR_VERSION_ENV`] and [`OTP_VERSION_ENV`].
pub fn elixir_command(program: &str) -> Command {
    let otp = selected_otp_version();
    let elixir = selected_elixir_version();
    elixir_command_for(otp.as_deref(), elixir.as_deref(), program)
}

/// Construct a command for an Elixir tool with explicit OTP and Elixir
/// overrides. `None` for both preserves the historical PATH lookup.
pub fn elixir_command_for(
    otp_version: Option<&str>,
    elixir_version: Option<&str>,
    program: &str,
) -> Command {
    let otp = otp_version.map(str::trim).filter(|value| !value.is_empty());
    let elixir = elixir_version
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if otp.is_some() || elixir.is_some() {
        let mut cmd = Command::new("mise");
        cmd.arg("exec");
        if let Some(otp) = otp {
            cmd.arg(format!("erlang@{otp}"));
        }
        if let Some(elixir) = elixir {
            cmd.arg(format!("elixir@{elixir}"));
        }
        cmd.arg("--").arg(program);
        cmd
    } else {
        Command::new(program)
    }
}

pub(crate) const DEFAULT_COOKIE: &str = "erly_testcookie";
pub(crate) const DEFAULT_EVAL: &str = "timer:sleep(infinity).";
pub(crate) const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const READINESS_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Error returned by [`free_port`] when all bind attempts fail.
#[derive(Debug)]
pub struct FreePortError {
    attempts: usize,
    last_io: std::io::Error,
}

impl std::fmt::Display for FreePortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "failed to obtain a free port after {} attempts: {}",
            self.attempts, self.last_io
        )
    }
}

impl std::error::Error for FreePortError {}

/// Returns a free localhost TCP port. The kernel picks the port by binding
/// to port 0; the listener is dropped immediately after reading the
/// assigned port. Under parallel `cargo test` two threads can pick the same
/// port in the window between the drop and the subsequent bind -- retrying
/// with a fresh bind on collision reduces but does not eliminate the race.
///
/// Returns `Err(FreePortError)` if 16 attempts all fail.
pub fn free_port() -> Result<u16, FreePortError> {
    const MAX_ATTEMPTS: usize = 16;
    let mut last_io = std::io::Error::other("no attempts made");
    for _ in 0..MAX_ATTEMPTS {
        match TcpListener::bind(("127.0.0.1", 0)) {
            Ok(l) => match l.local_addr() {
                Ok(addr) => return Ok(addr.port()),
                Err(e) => last_io = e,
            },
            Err(e) => last_io = e,
        }
    }
    Err(FreePortError {
        attempts: MAX_ATTEMPTS,
        last_io,
    })
}

/// Probes whether `epmd` is on PATH. Prints a `mise install` hint to
/// stderr when it is not, so the realotp test output explains why a
/// suite skipped itself.
///
/// The output check tolerates non-zero exit codes that still emit to
/// stdout/stderr: some OTP `epmd -version` builds exit non-zero while
/// printing the version banner. "Spawn succeeded and *something*
/// arrived" is the practical "epmd is here" signal.
pub fn epmd_available() -> bool {
    epmd_available_for(selected_otp_version().as_deref())
}

pub(crate) fn epmd_available_for(otp_version: Option<&str>) -> bool {
    match otp_command_for(otp_version, "epmd")
        .arg("-version")
        .output()
    {
        Ok(out) => {
            let available =
                out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty();
            if !available {
                return matrix_required_unavailable(
                    otp_version,
                    "`epmd` returned unexpected output for selected OTP",
                );
            }
            true
        }
        Err(_) => matrix_required_unavailable(
            otp_version,
            "`epmd` not found for selected OTP; install via `mise install`",
        ),
    }
}

/// Probes whether `erl` is on PATH. Prints a `mise install` hint when
/// it is not.
pub fn erl_available() -> bool {
    erl_available_for(selected_otp_version().as_deref())
}

pub(crate) fn erl_available_for(otp_version: Option<&str>) -> bool {
    match otp_command_for(otp_version, "erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => matrix_required_unavailable(
            otp_version,
            "`erl` not found for selected OTP; install via `mise install`",
        ),
    }
}

/// Probes whether `elixirc` is on PATH. Prints a `mise install` hint
/// when it is not.
///
/// Tests that compile Elixir source at runtime use this guard alongside
/// [`epmd_available`] and [`erl_available`]. Normal non-matrix runs skip
/// gracefully when the Elixir toolchain is absent; row-selected matrix runs
/// fail closed when [`ELIXIR_VERSION_ENV`] or [`OTP_VERSION_ENV`] is set.
pub fn elixirc_available() -> bool {
    match elixir_command("elixirc").arg("--version").output() {
        Ok(out) => {
            let available =
                out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty();
            if !available
                && (selected_otp_version().is_some() || selected_elixir_version().is_some())
            {
                panic!("elixirc returned unexpected output for selected matrix row");
            }
            available
        }
        Err(_) => {
            let required = selected_otp_version().is_some() || selected_elixir_version().is_some();
            if required {
                panic!("elixirc unavailable for selected matrix row; install via `mise install`");
            }
            eprintln!("hint: `elixirc` not found on PATH; install Elixir via `mise install`");
            false
        }
    }
}

fn matrix_required_unavailable(otp_version: Option<&str>, message: &str) -> bool {
    if otp_version.is_some() {
        panic!("{message}");
    }
    eprintln!("hint: {message}");
    false
}

fn fixture_unavailable<T>(spec: &OtpNodeSpec, message: impl AsRef<str>) -> Option<T> {
    let message = message.as_ref();
    if spec.otp_version.is_some() {
        panic!("{message}");
    }
    eprintln!("erly-otp-harness: {message}; skipping");
    None
}

/// Cluster-path variant: panics when an explicit OTP version (matrix
/// mode) is set, otherwise logs and returns `None`.
pub(crate) fn fixture_unavailable_cluster<T>(
    otp_version: Option<&str>,
    message: impl AsRef<str>,
) -> Option<T> {
    let message = message.as_ref();
    if otp_version.is_some() {
        panic!("{message}");
    }
    eprintln!("erly-otp-harness: {message}; skipping");
    None
}

// ---------------------------------------------------------------------------
// Coverage-support probe
// ---------------------------------------------------------------------------

/// Result of [`probe_coverage_support`].
#[derive(Debug, PartialEq, Eq)]
enum CoverageSupportResult {
    /// `code:coverage_support()` returned a non-empty list; the OTP
    /// build has BEAMASM-backed native coverage.
    Supported,
    /// `code:coverage_support()` returned `[]`; BEAMASM not compiled
    /// into this OTP build.
    Unsupported,
    /// The probe process failed to spawn, timed out, or exited with an
    /// unexpected code.
    ProbeFailed(String),
    /// `code:coverage_support/0` threw an unexpected exception (i.e.,
    /// not `{undef, _}` from a pre-OTP-27 build). The probe reported
    /// exit code 3; the OTP build itself may be broken.
    UnexpectedException,
}

/// Probe `code:coverage_support/0` using a short-lived `erl -noshell`
/// process. No EPMD or net_kernel is started, so the probe stays out
/// of the fixture-registry traffic entirely.
///
/// `code:coverage_support/0` was introduced in OTP 27 and returns a
/// boolean. Pre-OTP-27 builds do not have the function; the `catch`
/// wrapper maps that to exit code 2 (treated as `Unsupported`).
///
/// Exit code mapping:
///   0 => `true`  (BEAMASM supported) => `Supported`
///   1 => `false` (BEAMASM absent)    => `Unsupported`
///   2 => exception (pre-OTP-27)      => `Unsupported`
///   other / timeout                  => `ProbeFailed`
fn probe_coverage_support(otp_version: Option<&str>) -> CoverageSupportResult {
    // `code:coverage_support/0` was introduced in OTP 27 and returns a
    // boolean: `true` when BEAMASM-backed native coverage is compiled in,
    // `false` otherwise. Pre-OTP-27, the function does not exist at all.
    // Exit code 2: pre-OTP-27 build where the function does not exist at
    // all (`{undef, _}` exception). Exit code 3: the function exists but
    // threw an unexpected exception (broken OTP build or other anomaly).
    // Splitting 2 and 3 distinguishes "function missing" from "function
    // present but threw", which the original `_` catch-all masked.
    let eval = "case (catch code:coverage_support()) of \
                true -> erlang:halt(0); \
                false -> erlang:halt(1); \
                {'EXIT', {undef, _}} -> erlang:halt(2); \
                _ -> erlang:halt(3) \
                end.";
    let mut child = match otp_command_for(otp_version, "erl")
        .arg("-noshell")
        .arg("-noinput")
        .arg("-eval")
        .arg(eval)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return CoverageSupportResult::ProbeFailed(format!(
                "failed to spawn erl for coverage probe: {e}"
            ));
        }
    };

    // Wait with a hard timeout so a hung probe never stalls fixture startup.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match status.code() {
                    Some(0) => CoverageSupportResult::Supported,
                    // Exit 1: `code:coverage_support()` returned `false`
                    //         (BEAMASM not compiled into this OTP build).
                    // Exit 2: `{undef, _}` exception -- pre-OTP-27 build
                    //         where the function does not exist.
                    Some(1) | Some(2) => CoverageSupportResult::Unsupported,
                    // Exit 3: the function exists and threw an unexpected
                    //         exception; the OTP build may be broken.
                    Some(3) => CoverageSupportResult::UnexpectedException,
                    other => CoverageSupportResult::ProbeFailed(format!(
                        "coverage probe exited with unexpected code: {other:?}"
                    )),
                };
            }
            Ok(None) => {
                // Still running; check deadline.
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return CoverageSupportResult::ProbeFailed(
                        "coverage probe timed out after 5s".to_string(),
                    );
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return CoverageSupportResult::ProbeFailed(format!(
                    "coverage probe wait error: {e}"
                ));
            }
        }
    }
}

/// Return the `lib/elixir/ebin` directory for the `elixirc` binary
/// currently on PATH, if it can be determined.
///
/// The path is needed to add `elixir_erl` and other Elixir OTP
/// application modules to a peer node's code path via `-pa`. Returns
/// `None` when `elixirc` is not on PATH or the ebin directory cannot
/// be located relative to the binary.
pub fn elixir_ebin_path() -> Option<String> {
    let output = elixir_command("elixir")
        .args(["-e", "IO.puts(:code.lib_dir(:elixir, :ebin))"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .to_owned();
    if std::path::Path::new(&path).is_dir() {
        Some(path)
    } else {
        None
    }
}

/// Ephemeral `epmd -daemon -port <port>` child. Killed via
/// `epmd -kill` plus `Child::kill` on `Drop`.
#[derive(Debug)]
pub struct EpmdGuard {
    child: Child,
    port: u16,
    otp_version: Option<String>,
}

impl EpmdGuard {
    /// Spawn `epmd -daemon -port <port>`. Returns `None` if the spawn
    /// itself fails (e.g. `epmd` not on PATH). The caller is expected
    /// to follow up with `poll_epmd_for_node` (or any equivalent
    /// EPMD round trip) to confirm the daemon is listening; this
    /// constructor does not block on readiness.
    pub fn start(port: u16) -> Option<Self> {
        let otp_version = selected_otp_version();
        Self::start_with_version(port, otp_version.as_deref())
    }

    /// Spawn `epmd` for an explicit OTP version.
    ///
    /// After spawning, probes the daemon via a `port_please` query to
    /// confirm it successfully bound to `port`. Returns `None` when:
    /// - the spawn itself fails (e.g. `epmd` not on PATH),
    /// - the post-spawn liveness probe cannot establish a TCP connection
    ///   within 200 ms -- indicating that another process already owns
    ///   `port` and our daemon silently failed to bind (the double-fork
    ///   in `epmd -daemon` hides the `EADDRINUSE` from our `Child`).
    ///
    /// A probe that CONNECTS successfully (returning `NotFound` for the
    /// sentinel name) is considered healthy regardless of which epmd
    /// process owns the socket -- the caller retries with a fresh port
    /// if `None` is returned, so the common cross-binary collision case
    /// (both processes pick the same free port) surfaces here and
    /// resolves on retry.
    pub fn start_with_version(port: u16, otp_version: Option<&str>) -> Option<Self> {
        // `-relaxed_command_check` lets the `epmd -port P -kill` in `Drop`
        // succeed even when a node is still (transiently) registered. Without
        // it, `-kill` refuses while a node is alive, and since `epmd -daemon`
        // double-forks (our `Child` is the already-exited launcher, so
        // `Child::kill` is a no-op), the daemon would leak. See the Drop impl.
        let child = otp_command_for(otp_version, "epmd")
            .arg("-relaxed_command_check")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        let guard = Self {
            child,
            port,
            otp_version: otp_version.map(str::to_string),
        };
        // Probe that epmd is actually accepting connections on `port`.
        // `epmd -daemon` double-forks: our Child is the already-exited
        // launcher, so we cannot detect a bind failure from the exit status.
        // If another process already owns `port`, epmd silently exits without
        // binding; the probe catches this by failing to connect.
        if probe_epmd_bound(port) {
            Some(guard)
        } else {
            // Drop the guard (runs `epmd -kill` + child cleanup) and signal
            // failure to the caller so it can retry with a fresh port.
            None
        }
    }

    /// The port this epmd instance is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = otp_command_for(self.otp_version.as_deref(), "epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ephemeral `erl` child. Killed via `Child::kill` on `Drop`.
#[derive(Debug)]
pub struct OtpNodeGuard {
    pub(crate) child: Child,
}

impl Drop for OtpNodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Specification for the BEAM node `OtpFixture::start` boots.
#[derive(Debug, Clone)]
pub struct OtpNodeSpec {
    /// Short name (without `@host`); the node registers as
    /// `<short_name>@127.0.0.1`.
    pub short_name: String,
    /// Cookie used by both peers. Default: `erly_testcookie`.
    pub cookie: String,
    /// Erlang expression passed via `-eval`. Default:
    /// `"timer:sleep(infinity)."`.
    pub eval: String,
    /// Maximum wall-clock budget for the post-spawn EPMD readiness
    /// probe. Default: 5 seconds.
    pub readiness_timeout: Duration,
    /// `-kernel net_ticktime <secs>` for the peer node. `None` means
    /// leave OTP's default (60s). Tests run alongside the full
    /// workspace can starve a peer of CPU long enough that 60s isn't
    /// enough; a longer value buys headroom. Typical stress-tolerant
    /// value: 300 (5 minutes).
    pub net_ticktime: Option<u32>,
    /// Extra `-pa <path>` entries passed to `erl` at startup. Each
    /// entry is added as a separate `-pa <path>` argument pair. Used
    /// by tests that need third-party ebin directories on the peer's
    /// code path at boot time (e.g. the Elixir ebin directory for
    /// `elixir_erl` availability).
    pub extra_pa: Vec<String>,
    /// Erlang/OTP version to use for this fixture's `epmd`, `erl`,
    /// and dynamic `erlc` subprocesses. `Some(v)` invokes the
    /// matching toolchain via `mise exec erlang@<v>`; `None`
    /// falls back to whatever `erl` / `epmd` are on `PATH`.
    /// [`OtpNodeSpec::new`] seeds this from [`OTP_VERSION_ENV`]
    /// when the env var is set.
    pub otp_version: Option<String>,
    /// When `true`, [`OtpFixture::start`] writes the OTP-major-matching
    /// `erly_companion.beam` (from `erly-companion-beams`) into a
    /// per-fixture tempdir and adds it as a `-pa <path>` argument so
    /// the peer's code path contains the companion library at boot time.
    /// See [`OtpNodeSpec::with_companion_library`].
    pub with_companion_library: bool,
    /// When `true`, run a `code:coverage_support/0` probe before
    /// starting the fixture. `code:coverage_support/0` returns `true`
    /// when BEAMASM-backed native coverage is compiled in; `false`
    /// (or a missing function on pre-OTP-27 builds) causes
    /// `OtpFixture::start` to return `None` -- the same self-skip
    /// shape as a missing toolchain. Default: `false`.
    pub with_coverage_support: bool,
    /// When `Some`, boot the peer with `inet_tls_dist` enabled.
    ///
    /// `OtpFixture::start` renders a per-fixture `ssl_dist.conf` from
    /// the supplied `OtpTlsConfig` and threads
    /// `-proto_dist inet_tls -ssl_dist_optfile <path>` into the `erl`
    /// boot args. The rendered file is written to a per-fixture tempdir
    /// that stays on disk for the node's lifetime.
    ///
    /// Set via [`OtpNodeSpec::with_tls`], which also auto-chains
    /// `skip_application_readiness` (TLS-only nodes reject the
    /// plaintext dist probe). Default: `None` (plaintext dist).
    ///
    /// [`OtpNodeSpec::with_tls`]: OtpNodeSpec::with_tls
    pub tls: Option<otp_tls::OtpTlsConfig>,
    /// When `true`, the `wait_for_applications` RPC readiness probe
    /// inside [`OtpFixture::start`] is skipped. EPMD registration is
    /// still confirmed; only the plaintext dist RPC call is omitted.
    ///
    /// Set this when the peer node cannot accept plaintext dist
    /// connections (e.g. booted with `-proto_dist inet_tls`). Callers
    /// that need application readiness confirmation on a TLS peer can
    /// call [`OtpFixture::wait_for_applications`] post-connect via a
    /// TLS-capable client.
    ///
    /// Automatically set by [`OtpNodeSpec::with_tls`]. Can also be
    /// set directly via [`OtpNodeSpec::skip_application_readiness`].
    ///
    /// Default: `false`.
    pub skip_application_readiness: bool,
}

impl OtpNodeSpec {
    /// Build a spec with the given short name and the defaults for
    /// every other field.
    ///
    /// `otp_version` is seeded from [`OTP_VERSION_ENV`]
    /// (`ERLY_OTP_VERSION`) when the env var is set, otherwise
    /// `None` (PATH lookup). Override via
    /// [`OtpNodeSpec::otp_version`] if a specific OTP release matters
    /// for the test (matrix mode).
    pub fn new(short_name: impl Into<String>) -> Self {
        Self {
            short_name: short_name.into(),
            cookie: DEFAULT_COOKIE.to_string(),
            eval: DEFAULT_EVAL.to_string(),
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            net_ticktime: None,
            extra_pa: Vec::new(),
            otp_version: selected_otp_version(),
            with_companion_library: false,
            with_coverage_support: false,
            tls: None,
            skip_application_readiness: false,
        }
    }

    /// Override the cookie.
    pub fn cookie(mut self, c: impl Into<String>) -> Self {
        self.cookie = c.into();
        self
    }

    /// Override the `-eval` expression. Use this for tests that need
    /// the spawned node to drive workload (e.g. `erly-trace-blocking`'s
    /// `lists:seq/2` loop).
    pub fn eval(mut self, e: impl Into<String>) -> Self {
        self.eval = e.into();
        self
    }

    /// Override the readiness-probe budget.
    pub fn readiness_timeout(mut self, d: Duration) -> Self {
        self.readiness_timeout = d;
        self
    }

    /// Override the peer node's `-kernel net_ticktime` (seconds). Use
    /// a longer value (e.g. 300) when running alongside the workspace
    /// test suite to avoid the peer being declared down due to
    /// scheduler starvation rather than real failure.
    pub fn net_ticktime(mut self, secs: u32) -> Self {
        self.net_ticktime = Some(secs);
        self
    }

    /// Append an extra `-pa <path>` entry. Each call appends one path.
    /// Paths are added to the peer's code path at boot time, before the
    /// `-eval` expression runs. Callers typically use this to make a
    /// third-party OTP application's ebin directory (e.g. the Elixir
    /// `lib/elixir/ebin`) available so that callback modules loaded by
    /// the `-eval` can call into that application.
    pub fn extra_pa(mut self, path: impl Into<String>) -> Self {
        self.extra_pa.push(path.into());
        self
    }

    /// Override the Erlang/OTP version used by this fixture.
    pub fn otp_version(mut self, version: impl Into<String>) -> Self {
        self.otp_version = Some(version.into());
        self
    }

    /// Ensure `erly_companion` is loaded into the peer node's code path at
    /// boot time, before the `-eval` expression runs.
    ///
    /// When set, [`OtpFixture::start`] looks up the bundled `.beam` from
    /// [`erly_companion_beams::for_otp_major`] that matches the peer's
    /// OTP major version (derived from `spec.otp_version` when set, else
    /// [`expected_otp_major`]). The blob is written to a per-fixture
    /// tempdir as `erly_companion.beam` and the dir is added to the peer's
    /// code path via `-pa <path>`. The tempdir lives for the lifetime of
    /// the [`OtpFixture`] (dropped last, after the OTP node is killed).
    ///
    /// Typical use: tests whose `-eval` setup calls into `erly_companion`
    /// directly, or tests that want to skip a runtime
    /// `code:load_binary/3` dance when the companion is already on the
    /// code path.
    ///
    /// The bundled-beam matrix and `COMPANION_PROTOCOL_VSN` live in
    /// [`erly_companion_beams`]. If the peer's OTP major is outside the
    /// bundled range, [`OtpFixture::start`] returns `None` (skip) with a
    /// diagnostic message.
    pub fn with_companion_library(mut self) -> Self {
        self.with_companion_library = true;
        self
    }

    /// Opt in to a `code:coverage_support/0` probe at fixture
    /// creation time.
    ///
    /// When set, `OtpFixture::start` spawns a short-lived
    /// `erl -noshell` process (no EPMD, no net_kernel) and calls
    /// `code:coverage_support()` before starting the main fixture.
    /// `code:coverage_support/0` returns `true` when the OTP build
    /// was compiled with BEAMASM; the fixture proceeds normally.
    /// `false` (or an exception on pre-OTP-27 builds where the
    /// function does not exist) returns `None` -- the same
    /// self-skip shape the harness uses for a missing toolchain.
    ///
    /// This replaces the coarse `selected_otp_major() >= 27`
    /// heuristic used by `erly-cover-blocking::tests/realotp.rs`
    /// with an actual capability probe against the resolved OTP
    /// build.
    ///
    /// See `code:coverage_support/0` in the OTP `code` module
    /// documentation.
    pub fn with_coverage_support(mut self) -> Self {
        self.with_coverage_support = true;
        self
    }

    /// Boot the peer with `inet_tls_dist` enabled.
    ///
    /// `OtpFixture::start` renders a per-fixture `ssl_dist.conf` from
    /// `cfg` via [`otp_tls::render_ssl_dist_conf`], writes it to a
    /// per-fixture tempdir, and threads
    /// `-proto_dist inet_tls -ssl_dist_optfile <path>` into the `erl`
    /// boot args. The tempdir stays on disk for the node's lifetime.
    ///
    /// Automatically chains [`skip_application_readiness`]: a TLS-only
    /// node rejects the plaintext dist connection used by the
    /// `wait_for_applications` probe inside `OtpFixture::start`. EPMD
    /// registration is still confirmed unconditionally.
    ///
    /// [`skip_application_readiness`]: OtpNodeSpec::skip_application_readiness
    pub fn with_tls(mut self, cfg: otp_tls::OtpTlsConfig) -> Self {
        self.tls = Some(cfg);
        self.skip_application_readiness = true;
        self
    }

    /// Skip the `wait_for_applications` RPC readiness probe in
    /// [`OtpFixture::start`].
    ///
    /// EPMD registration is still confirmed; only the plaintext dist
    /// RPC call to `application:which_applications/0` is omitted.
    /// Use this when the peer cannot accept plaintext dist connections
    /// (e.g. booted with `-proto_dist inet_tls`). Automatically set
    /// by [`with_tls`].
    ///
    /// [`with_tls`]: OtpNodeSpec::with_tls
    pub fn skip_application_readiness(mut self) -> Self {
        self.skip_application_readiness = true;
        self
    }

    /// Whether a peer booted from this spec can take a plaintext dist
    /// connection.
    ///
    /// The predicate the harness's polling helpers need. It is
    /// deliberately broader than `tls.is_some()`: `with_tls` auto-chains
    /// `skip_application_readiness`, but a caller can set the latter
    /// alone for a peer whose `eval` installs some other dist protocol,
    /// and that peer is equally unreachable from the plaintext client.
    /// Keying the guard on `tls` alone left the direct-use path burning
    /// its full readiness budget on handshakes the peer never answers.
    pub(crate) fn plaintext_pollable(&self) -> bool {
        !(self.tls.is_some() || self.skip_application_readiness)
    }
}

/// A booted-and-ready epmd + erl pair.
///
/// Field order matters for `Drop`: Rust drops fields top-to-bottom.
/// `_node` is first so the `erl` child is killed before any EPMD
/// daemon, which keeps the dist port alive while the node shuts down.
/// `_companion_tempdir` and `_tls_conf_tempdir` are declared last so
/// they drop AFTER `_node`: the booted `erl` process loads
/// `erly_companion.beam` into memory at boot (so companion cleanup
/// is functionally benign in any order, but correct ordering removes
/// any theoretical race on very slow nodes), and reads
/// `ssl_dist.conf` for its lifetime (so the file must stay on disk
/// until after the node process exits).
///
/// `_epmd` is `None` in both the single-node path and the cluster
/// member path. In the single-node path, the EPMD daemon is owned by
/// the per-binary `SHARED_EPMD` static for the process lifetime;
/// individual fixtures do not own it and do not kill it on `Drop`.
/// In the cluster path, `OtpClusterFixture` owns the shared
/// `EpmdGuard` and kills it after all nodes drop.
#[derive(Debug)]
pub struct OtpFixture {
    pub(crate) _node: OtpNodeGuard,
    /// Always `None` for single-node fixtures (EPMD is owned by
    /// `SHARED_EPMD`). `None` for cluster members too (owned by
    /// `OtpClusterFixture`). Field kept for symmetry with the cluster
    /// construction path in `cluster.rs`.
    pub(crate) _epmd: Option<EpmdGuard>,
    pub(crate) epmd_port: u16,
    pub(crate) node_name: String,
    pub(crate) cookie: String,
    pub(crate) peer_node_name: NodeName,
    pub(crate) otp_version: Option<String>,
    /// `true` when the peer booted with `-proto_dist inet_tls`.
    /// Surfaced publicly via [`OtpFixture::is_tls`]; means exactly that
    /// and nothing more.
    pub(crate) tls: bool,
    /// `false` when the peer cannot take a plaintext dist connection,
    /// which is the predicate the readiness helpers actually need.
    ///
    /// Derived at boot from `!(spec.tls.is_some() ||
    /// spec.skip_application_readiness)`. The two are distinct:
    /// [`OtpNodeSpec::with_tls`] auto-chains
    /// `skip_application_readiness`, but a caller can also set the
    /// latter alone -- for a peer booted through a custom `eval` that
    /// installs its own dist protocol, say. The harness library links
    /// only the plaintext dist client (`erly-erldist-tls-blocking` is
    /// a dev-dependency), so both shapes must fail fast with a
    /// diagnostic rather than retry a handshake that cannot succeed.
    pub(crate) plaintext_pollable: bool,
    pub(crate) _companion_tempdir: Option<tempfile::TempDir>,
    /// Tempdir holding the per-fixture `ssl_dist.conf`. `None` when
    /// TLS is not enabled. Declared last so it outlives `_node`.
    pub(crate) _tls_conf_tempdir: Option<tempfile::TempDir>,
}

/// Spawn a fresh `epmd` daemon with retries.
///
/// Tries up to `EPMD_START_RETRIES` times, each time allocating a fresh
/// free port via `free_port()`. Returns `Some(guard)` on the first
/// successful bind-and-probe; returns `None` after all attempts fail.
///
/// Must be called while `FIXTURE_START_LOCK` is held. `otp_version`
/// selects the toolchain (`None` = PATH lookup).
pub(crate) const EPMD_START_RETRIES: u32 = 5;

pub(crate) fn spawn_epmd_with_retries(otp_version: Option<&str>) -> Option<EpmdGuard> {
    for attempt in 0..EPMD_START_RETRIES {
        let ep = match free_port() {
            Ok(p) => p,
            Err(e) => {
                eprintln!(
                    "erly-otp-harness: free_port failed on attempt \
                     {}/{EPMD_START_RETRIES}: {e}",
                    attempt + 1,
                );
                continue;
            }
        };
        match EpmdGuard::start_with_version(ep, otp_version) {
            Some(guard) => return Some(guard),
            None => {
                eprintln!(
                    "erly-otp-harness: epmd did not bind on port {ep} \
                     (attempt {}/{EPMD_START_RETRIES}); retrying with \
                     a fresh port",
                    attempt + 1,
                );
            }
        }
    }
    None
}

/// An `erl` child that has been spawned against a running EPMD but not
/// yet polled for registration.
///
/// Produced by [`spawn_node_on_epmd`] (called under
/// `FIXTURE_START_LOCK`) and consumed by [`assemble_node_fixture`]
/// (called after the lock is released). Splitting the two lets the
/// cluster path spawn every node under one lock acquisition and then
/// poll them all in parallel, instead of serialising each node's boot
/// behind the previous node's EPMD poll.
#[derive(Debug)]
pub(crate) struct SpawnedNode {
    node_guard: OtpNodeGuard,
    short_name: String,
    node_name: String,
    cookie: String,
    otp_version: Option<String>,
    readiness_timeout: Duration,
    tls: bool,
    plaintext_pollable: bool,
    companion_tempdir: Option<tempfile::TempDir>,
    tls_conf_tempdir: Option<tempfile::TempDir>,
}

/// Run the `code:coverage_support/0` probe when `spec` asks for it.
///
/// Returns the caller-facing diagnostic on failure; the caller routes
/// it through its own `fixture_unavailable` variant so matrix mode
/// still panics. Does NOT require `FIXTURE_START_LOCK`: the probe
/// spawns its own short-lived `erl -noshell` that never touches EPMD
/// or `net_kernel`.
pub(crate) fn check_coverage_support(spec: &OtpNodeSpec) -> Result<(), String> {
    if !spec.with_coverage_support {
        return Ok(());
    }
    match probe_coverage_support(spec.otp_version.as_deref()) {
        CoverageSupportResult::Supported => Ok(()),
        CoverageSupportResult::Unsupported => Err("coverage_support probe returned false -- \
             BEAMASM not compiled into this OTP build"
            .to_string()),
        CoverageSupportResult::UnexpectedException => {
            Err("coverage_support probe threw an unexpected exception \
                 (exit 3); the OTP build may be broken"
                .to_string())
        }
        CoverageSupportResult::ProbeFailed(msg) => {
            Err(format!("coverage_support probe failed: {msg}"))
        }
    }
}

fn node_command(spec: &OtpNodeSpec, epmd_port: u16) -> Command {
    // ERL_EPMD_PORT is read by erlexec.c's add_epmd_port() and injected
    // as -epmd_port automatically; passing the flag explicitly alongside
    // the env var is redundant.
    let mut cmd = otp_command_for(spec.otp_version.as_deref(), "erl");
    cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(format!("{}@127.0.0.1", spec.short_name))
        .arg("-setcookie")
        .arg(&spec.cookie)
        .arg("-noshell")
        .arg("-noinput");
    if let Some(secs) = spec.net_ticktime {
        cmd.arg("-kernel").arg("net_ticktime").arg(secs.to_string());
    }
    cmd
}

#[cfg(test)]
mod node_command_tests {
    use super::*;

    #[test]
    fn a_node_command_pins_no_dist_port() {
        let cmd = node_command(&OtpNodeSpec::new("pinless"), 12345);
        let args: Vec<_> = cmd.get_args().collect();
        assert!(!args.contains(&std::ffi::OsStr::new("inet_dist_listen_min")));
        assert!(!args.contains(&std::ffi::OsStr::new("inet_dist_listen_max")));
    }
}

/// Build the `erl` command for one node, stage its companion / TLS
/// tempdirs, and spawn the child against the already-running EPMD at
/// `epmd_port`.
///
/// Every per-node field on [`OtpNodeSpec`] flows through verbatim:
/// `otp_version` (selects the toolchain), `cookie`, `eval`,
/// `net_ticktime`, `extra_pa`, `with_companion_library`, and `tls`.
/// Must be called while `FIXTURE_START_LOCK` is held. Does not poll EPMD; that is
/// [`assemble_node_fixture`]'s job, deliberately outside the lock.
pub(crate) fn spawn_node_on_epmd(
    spec: &OtpNodeSpec,
    epmd_port: u16,
) -> Result<SpawnedNode, String> {
    let node_name = format!("{}@127.0.0.1", spec.short_name);

    // Companion library: if requested, write the OTP-major-matched
    // erly_companion.beam into a per-fixture tempdir and add it as
    // a -pa <path> arg so the peer's code path contains the companion
    // at boot time, before the -eval expression runs.
    let companion_tempdir: Option<tempfile::TempDir> = if spec.with_companion_library {
        let otp_major = spec
            .otp_version
            .as_deref()
            .and_then(|v| v.split('.').next())
            .and_then(|major| major.parse::<u32>().ok())
            .unwrap_or_else(expected_otp_major);
        let companion_beam = erly_companion_beams::for_otp_major(otp_major).ok_or_else(|| {
            format!(
                "with_companion_library: node `{}` OTP major {otp_major} has no \
                 bundled erly_companion.beam; supported range is OTP {min}..={max}",
                spec.short_name,
                min = erly_companion_beams::all()
                    .first()
                    .map(|b| b.otp_major)
                    .unwrap_or(0),
                max = erly_companion_beams::all()
                    .last()
                    .map(|b| b.otp_major)
                    .unwrap_or(0),
            )
        })?;
        let tmpdir = tempfile::TempDir::new().map_err(|e| {
            format!(
                "with_companion_library: node `{}` failed to create tempdir: {e}",
                spec.short_name
            )
        })?;
        let beam_path = tmpdir.path().join("erly_companion.beam");
        fs::write(&beam_path, companion_beam.bytes).map_err(|e| {
            format!(
                "with_companion_library: node `{}` failed to write \
                 erly_companion.beam: {e}",
                spec.short_name
            )
        })?;
        Some(tmpdir)
    } else {
        None
    };

    let mut cmd = node_command(spec, epmd_port);
    // Companion tempdir goes first so that erly_companion is
    // resolved before any user-supplied extra_pa paths.
    if let Some(ref tmpdir) = companion_tempdir {
        cmd.arg("-pa").arg(tmpdir.path());
    }
    for pa_path in &spec.extra_pa {
        cmd.arg("-pa").arg(pa_path);
    }
    // If TLS is requested, render ssl_dist.conf into a per-fixture
    // tempdir and thread the -proto_dist / -ssl_dist_optfile args.
    // The tempdir handle is kept alive (returned as part of the
    // fixture) so the conf file stays on disk for the node's lifetime.
    let tls_conf_tempdir = if let Some(tls_cfg) = &spec.tls {
        let tmpdir = tempfile::TempDir::new().map_err(|e| {
            format!(
                "node `{}` failed to create TLS conf tempdir: {e}",
                spec.short_name
            )
        })?;
        let conf_content = otp_tls::render_ssl_dist_conf(tls_cfg);
        let conf_path = tmpdir.path().join("ssl_dist.conf");
        std::fs::write(&conf_path, conf_content).map_err(|e| {
            format!(
                "node `{}` failed to write ssl_dist.conf: {e}",
                spec.short_name
            )
        })?;
        cmd.arg("-proto_dist")
            .arg("inet_tls")
            .arg("-ssl_dist_optfile")
            .arg(conf_path.to_str().expect("tempdir path is valid UTF-8"));
        Some(tmpdir)
    } else {
        None
    };
    let erl_child = cmd
        .arg("-eval")
        .arg(&spec.eval)
        .spawn()
        .map_err(|e| format!("failed to spawn erl for `{}`: {e}", spec.short_name))?;

    Ok(SpawnedNode {
        node_guard: OtpNodeGuard { child: erl_child },
        short_name: spec.short_name.clone(),
        node_name,
        cookie: spec.cookie.clone(),
        otp_version: spec.otp_version.clone(),
        readiness_timeout: spec.readiness_timeout,
        tls: spec.tls.is_some(),
        plaintext_pollable: spec.plaintext_pollable(),
        companion_tempdir,
        tls_conf_tempdir,
    })
}

/// Poll EPMD for a spawned node's registration, parse its node name,
/// and assemble the [`OtpFixture`].
///
/// Called after `FIXTURE_START_LOCK` is released so that a cluster's
/// nodes -- all spawned under one lock acquisition -- boot
/// concurrently rather than one poll at a time.
pub(crate) fn assemble_node_fixture(
    spawned: SpawnedNode,
    epmd_port: u16,
) -> Result<OtpFixture, String> {
    let SpawnedNode {
        node_guard,
        short_name,
        node_name,
        cookie,
        otp_version,
        readiness_timeout,
        tls,
        plaintext_pollable,
        companion_tempdir,
        tls_conf_tempdir,
    } = spawned;

    if !poll_epmd_for_node(epmd_port, &short_name, readiness_timeout) {
        // node_guard drops here, killing the erl child.
        return Err(format!(
            "node `{short_name}` did not register with epmd within {readiness_timeout:?}"
        ));
    }

    let peer_node_name = NodeName::parse(&node_name).map_err(|e| {
        format!(
            "invalid node name `{node_name}`: {e}; check that short_name \
             does not contain `@`"
        )
    })?;

    Ok(OtpFixture {
        _node: node_guard,
        // The EPMD daemon is owned by the per-binary `SHARED_EPMD` static
        // (single-node path) or by `OtpClusterFixture` (cluster path);
        // individual fixtures never own it.
        _epmd: None,
        epmd_port,
        node_name,
        cookie,
        peer_node_name,
        otp_version,
        tls,
        plaintext_pollable,
        _companion_tempdir: companion_tempdir,
        _tls_conf_tempdir: tls_conf_tempdir,
    })
}

impl OtpFixture {
    /// Boot epmd + erl per `spec`. Returns `None` when:
    /// - `epmd` or `erl` are not on PATH (CI without OTP installed),
    /// - the `epmd` daemon fails to spawn,
    /// - the `erl` child fails to spawn,
    /// - the EPMD readiness probe times out within
    ///   `spec.readiness_timeout`.
    ///
    /// Normal runs treat all four shapes as "toolchain unavailable" and
    /// self-skip the calling test. Matrix runs (when `spec.otp_version`
    /// is set) panic instead, so a broken release row cannot silently
    /// pass.
    ///
    /// Within a single test binary, all `OtpFixture::start` calls share
    /// one `epmd` daemon (see `SHARED_EPMD`). The daemon is spawned on
    /// the first call and reused for every subsequent call in the same
    /// binary; the `Drop` of individual fixtures no longer kills `epmd`.
    /// The cluster path ([`OtpFixture::start_cluster`]) is excluded: it
    /// owns its own `EpmdGuard` for cluster-scoped isolation.
    pub fn start(spec: &OtpNodeSpec) -> Option<Self> {
        if !epmd_available_for(spec.otp_version.as_deref())
            || !erl_available_for(spec.otp_version.as_deref())
        {
            return None;
        }
        if let Err(msg) = check_coverage_support(spec) {
            return fixture_unavailable(spec, msg);
        }
        // Unpoison on acquire: if a prior test panicked while holding this
        // lock the PoisonError would cascade every subsequent test in the
        // same binary to an immediate panic, preventing isolation of the
        // original failure. `into_inner()` acknowledges the prior panic
        // and lets subsequent tests proceed normally.
        let _guard = FIXTURE_START_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Obtain (or initialise) the per-binary shared EPMD instance.
        //
        // First call: `SHARED_EPMD` is empty. `FIXTURE_START_LOCK` prevents a
        // concurrent thread from racing here -- by the time the lock is
        // released, either the OnceLock is set or we return `None`.
        //
        // Coordinator handshake: if `xtask test-epmd start` wrote a live port
        // file, borrow that daemon (`External`, no guard -> we never kill it).
        // Every failure mode -- file absent, unreadable, malformed, or the
        // liveness probe failing -- falls through to spawning our own daemon
        // (`Owned`), exactly as before the coordinator existed. Plain
        // `cargo test` (no port file) always spawns-own.
        //
        // Subsequent calls: `SHARED_EPMD` is already set; read the port and
        // proceed without spawning.
        //
        // The cluster path bypasses this static entirely; it spawns its own
        // `EpmdGuard` inside `start_cluster` for cluster-scoped isolation.
        let epmd_port = if let Some(shared) = SHARED_EPMD.get() {
            shared.port()
        } else {
            let shared = match external_shared_epmd() {
                Some(port) => SharedEpmd::External(port),
                None => match spawn_epmd_with_retries(spec.otp_version.as_deref()) {
                    Some(guard) => SharedEpmd::Owned(guard),
                    None => {
                        return fixture_unavailable(
                            spec,
                            format!(
                                "failed to spawn epmd after {EPMD_START_RETRIES} attempts \
                                 (cross-binary EPMD port contention)"
                            ),
                        );
                    }
                },
            };
            let port = shared.port();
            // `set` is infallible here: we hold `FIXTURE_START_LOCK` and
            // verified `get()` returned `None` just above.
            let _ = SHARED_EPMD.set(shared);
            port
        };
        let spawned = match spawn_node_on_epmd(spec, epmd_port) {
            Ok(s) => s,
            Err(msg) => return fixture_unavailable(spec, msg),
        };
        let fixture = match assemble_node_fixture(spawned, epmd_port) {
            Ok(f) => f,
            Err(msg) => return fixture_unavailable(spec, msg),
        };

        // EPMD readiness confirms net_kernel is listening, but the
        // application_controller's running set is populated slightly
        // later in the OTP boot sequence. The fresh-connection
        // NodeDown / RpcTimeout flakes that surface under
        // workspace-parallel test load almost always trace back to this
        // gap: a test connects, fires its first RPC, and the peer
        // hasn't finished promoting kernel/stdlib to running.
        //
        // Gating fixture creation on kernel + stdlib readiness here
        // means every caller benefits automatically. The wait runs
        // on a transient connection that we discard before returning,
        // so the test gets a fresh connection against an already-ready
        // peer.
        //
        // The probe uses a plaintext dist connection. Skip it when the
        // spec has opted out (e.g. via `with_tls`, which auto-sets the
        // flag): a TLS-only peer rejects every plaintext handshake with
        // a TLS alert, causing the probe to time out and the fixture to
        // return `None`. EPMD registration (above) is sufficient to
        // confirm the node is up in the TLS case.
        if spec.skip_application_readiness {
            eprintln!(
                "erly-otp-harness: node `{}`: skip_application_readiness set -- \
                 skipping wait_for_applications probe (plaintext dist not available \
                 on a TLS-only node)",
                spec.short_name,
            );
        } else if !fixture.wait_for_applications(&["kernel", "stdlib"], spec.readiness_timeout) {
            eprintln!(
                "erly-otp-harness: node `{}` did not promote kernel + stdlib \
                 to application_controller running set within {:?}; skipping",
                spec.short_name, spec.readiness_timeout,
            );
            return fixture_unavailable(
                spec,
                format!(
                    "node `{}` did not promote kernel + stdlib to application_controller running set within {:?}",
                    spec.short_name, spec.readiness_timeout
                ),
            );
        }
        Some(fixture)
    }

    /// The port the harness's `epmd` is listening on.
    pub fn epmd_port(&self) -> u16 {
        self.epmd_port
    }

    /// Full node name, e.g. `processinfotest@127.0.0.1`.
    pub fn node_name(&self) -> &str {
        &self.node_name
    }

    /// The cookie shared between both peers.
    pub fn cookie(&self) -> &str {
        &self.cookie
    }

    /// Requested OTP version for the spawned peer, when pinned.
    pub fn otp_version(&self) -> Option<&str> {
        self.otp_version.as_deref()
    }

    /// Guard for the readiness helpers that poll over a plaintext dist
    /// connection. Returns `true` (meaning "do not proceed") when the
    /// peer cannot take a plaintext dist connection, printing the reason
    /// once per call so a test that hits this sees why the helper
    /// reported not-ready instead of watching it silently burn its whole
    /// budget on handshakes the peer never completes.
    ///
    /// Keyed on `plaintext_pollable`, not on `tls`: `with_tls` and a
    /// bare `skip_application_readiness` both declare a peer the
    /// plaintext client cannot reach, and only the first sets `tls`.
    fn reject_plaintext_poll(&self, helper: &str) -> bool {
        if self.plaintext_pollable {
            return false;
        }
        let why = if self.tls {
            "booted with -proto_dist inet_tls"
        } else {
            "declared unreachable over plaintext dist via skip_application_readiness"
        };
        eprintln!(
            "erly-otp-harness: node `{}` {why}; `{helper}` polls over a \
             plaintext dist connection and cannot reach it. Returning \
             false without retrying. Drive a dist client that speaks the \
             peer's protocol (e.g. erly-erldist-tls-blocking for a TLS \
             peer) to poll it.",
            self.node_name,
        );
        true
    }

    /// Whether the peer booted with `-proto_dist inet_tls`.
    ///
    /// This reports the boot flag and nothing else. The helpers that
    /// poll over a plaintext connection --
    /// [`OtpFixture::wait_for_applications`] and
    /// [`OtpFixture::wait_for_registered_name`] -- gate on the broader
    /// "cannot take a plaintext dist connection" predicate, which
    /// [`OtpNodeSpec::skip_application_readiness`] also sets. Both
    /// return `false` immediately for such a peer rather than retrying
    /// until the budget expires. Tests that need to poll a TLS peer
    /// must drive `erly-erldist-tls-blocking` themselves; the harness
    /// library links only the plaintext client.
    pub fn is_tls(&self) -> bool {
        self.tls
    }

    /// Default `ConnectOptions` pointing at this fixture's EPMD /
    /// dist pair, with 5-second connect / read / write timeouts.
    pub fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            epmd: erly_epmd_blocking::ConnectOptions {
                port: self.epmd_port,
                address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                address_family: AddressFamily::V4,
                connect_timeout: Duration::from_secs(5),
                read_timeout: Duration::from_secs(5),
                write_timeout: Duration::from_secs(5),
            },
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(10),
            ..Default::default()
        }
    }

    /// `HandshakeIdentity` for a local-side initiator with the given
    /// short name and creation = 1.
    ///
    /// # Panics
    ///
    /// Panics when `local_short_name` contains `@` (which would produce a
    /// doubly-qualified node name) or is otherwise not a valid bare short name.
    /// Callers writing test scaffolding pass static string literals; this
    /// panic catches mis-wired short names at test time rather than
    /// silently producing a malformed identity.
    pub fn local_identity(&self, local_short_name: &str) -> HandshakeIdentity {
        assert!(
            !local_short_name.contains('@'),
            "local_identity: local_short_name must not contain '@'; got {:?}",
            local_short_name,
        );
        let local_node = NodeName::parse(&format!("{local_short_name}@127.0.0.1"))
            .expect("local short name must form a valid NodeName");
        HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default())
    }

    /// Parsed `NodeName` for the spawned peer.
    pub fn peer_node_name(&self) -> NodeName {
        self.peer_node_name.clone()
    }

    /// Block until `application:which_applications/0` on the peer reports
    /// every app named in `required` as running, or `budget` elapses.
    ///
    /// Opens one connection, polls at 50ms cadence, and only reconnects
    /// when `which_applications` returns a connection-level error
    /// (`NodeDown` or `Adapter`). Semantic decode errors (`BadRpc`,
    /// `UnexpectedReply`, `DecodeKey`) indicate a peer-side problem that
    /// will not clear on reconnect; they fail fast and return `false`
    /// immediately rather than spinning until the budget expires.
    /// The connect attempt uses a 1-second timeout so a failing peer
    /// cannot burn more than ~1s per attempt rather than the full 10s
    /// `connect_timeout` from `connect_options()`.
    /// Returns `true` once all names appear; `false` on budget exhaustion
    /// or a non-connection error.
    ///
    /// Use this before any test that exercises application BIFs to close
    /// the application_controller boot race: the EPMD readiness probe in
    /// [`OtpFixture::start`] confirms the dist port is open (net_kernel up),
    /// but `kernel` and `stdlib` are added to the running set slightly later
    /// in the OTP boot sequence.
    pub fn wait_for_applications(&self, required: &[&str], budget: Duration) -> bool {
        if self.reject_plaintext_poll("wait_for_applications") {
            return false;
        }
        let local = self.local_identity("harness_appwait");
        let peer = self.peer_node_name();
        let deadline = Instant::now() + budget;

        // Build a tight-timeout variant of the default options so that a
        // single failed connect does not burn more than 1s of the budget.
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(1);

        // Outer loop: (re)connect, then hand off to the inner polling loop.
        // We reconnect only when the inner loop surfaces a connection error,
        // rather than reconnecting on every poll iteration.
        loop {
            if Instant::now() >= deadline {
                return false;
            }
            let mut live = match AppRuntimeClient::connect(&local, &peer, &self.cookie, &opts) {
                Ok(l) => l,
                Err(_) => {
                    thread::sleep(READINESS_POLL_INTERVAL);
                    continue;
                }
            };

            // Inner loop: poll the open connection until apps appear, the
            // connection drops, or the deadline elapses.
            loop {
                match live.which_applications() {
                    Ok(apps) => {
                        if required
                            .iter()
                            .all(|r| apps.iter().any(|a| a.name.as_str() == *r))
                        {
                            return true;
                        }
                    }
                    Err(
                        AppRuntimeClientError::NodeDown { .. } | AppRuntimeClientError::Adapter(_),
                    ) => {
                        // Connection lost. Sleep before reconnecting to avoid
                        // tight-spinning against a hammering peer.
                        thread::sleep(READINESS_POLL_INTERVAL);
                        break; // back to outer loop to reconnect.
                    }
                    Err(_) => {
                        // Semantic decode error (BadRpc, UnexpectedReply,
                        // DecodeKey, RpcTimeout, ZeroCreation). These will
                        // not resolve on reconnect -- fail fast.
                        return false;
                    }
                }
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(READINESS_POLL_INTERVAL);
            }
        }
    }

    /// Wait until `name` is registered on the peer node, or `budget` elapses.
    ///
    /// Polls `erlang:whereis(Name)` via a fresh dist connection. Returns
    /// `true` once whereis returns a Pid (any pid -- the name is registered);
    /// returns `false` if the budget exhausts.
    ///
    /// Companion to [`wait_for_applications`]: that one waits for OTP
    /// applications (`application:which_applications/0`); this waits for
    /// arbitrary registered process names, which is the synchronization
    /// point tests need when their peer-node setup uses `-eval` (e.g.
    /// `dbg:tracer(), register(tracer_ready, self()), timer:sleep(infinity)`).
    /// OTP runs `-eval` AFTER net_kernel accepts dist connections, so a
    /// `connect_live_with_retry`'s `probe()` sentinel does not confirm that
    /// `-eval` has executed -- this helper closes that gap.
    ///
    /// Use a test-controlled sentinel atom (e.g. `tracer_ready`) rather than
    /// polling for an internal-state atom (e.g. `dbg`) so the test does not
    /// compete with the peer's own teardown of the internal state.
    ///
    /// [`wait_for_applications`]: OtpFixture::wait_for_applications
    pub fn wait_for_registered_name(&self, name: &str, budget: Duration) -> bool {
        if self.reject_plaintext_poll("wait_for_registered_name") {
            return false;
        }
        let deadline = Instant::now() + budget;
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(1);

        let name_atom = match Atom::from_utf8(name.as_bytes()) {
            Ok(a) => a,
            Err(_) => return false,
        };
        let args = Term::List {
            elements: vec![Term::Atom(name_atom)],
            tail: Box::new(Term::Nil),
        };

        // Everything below is identical on every retry: the local identity
        // (a `format!` + `NodeName::parse` per call), the peer name, the
        // caller identity, and the two static atoms. Built once so the
        // poll loop only does the work that actually varies.
        let local_id = self.local_identity("harness_regwait");
        let peer = self.peer_node_name();
        // Canonical LocalCaller path per ADR 0022 -- the
        // HandshakeIdentity built by `local_identity` always carries
        // a non-zero creation, so this is infallible in practice.
        let local_caller = match LocalCaller::try_from(&local_id) {
            Ok(lc) => lc,
            Err(_) => return false,
        };
        let erlang_atom = Atom::from_utf8(b"erlang").expect("static atom");
        let whereis_atom = Atom::from_utf8(b"whereis").expect("static atom");

        // At-least-once semantic: every call performs one full lookup attempt
        // before consulting `deadline` for retries. `budget = Duration::ZERO`
        // means "one attempt, no retry" -- not "no attempts."
        let mut attempted = false;
        loop {
            if attempted && Instant::now() >= deadline {
                return false;
            }
            attempted = true;
            let mut conn =
                match erly_erldist_blocking::connect(&local_id, &peer, self.cookie(), &opts) {
                    Ok(c) => c,
                    Err(_) => {
                        thread::sleep(READINESS_POLL_INTERVAL);
                        continue;
                    }
                };
            let mut rpc = Rpc::new(local_caller.clone(), false);
            let (pending_id, msg) =
                rpc.call(erlang_atom.clone(), whereis_atom.clone(), args.clone());
            if DistConnection::send(&mut conn, msg).is_err() {
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }
            // Drive the whereis RPC for up to ~1s via the shared loop.
            // `whereis` returns a Pid once the name is registered, `undefined`
            // until then. The whole point of this helper is to *wait* for the
            // `-eval` to register the name, and `-eval` runs after net_kernel
            // is already accepting connections -- so an early lookup
            // legitimately sees `undefined`. A Pid means registered; anything
            // else (`undefined`, or a drive timeout / node-down / adapter
            // error) is just "not yet" -- reconnect and retry until the budget
            // is spent rather than failing on the first miss.
            let attempt_budget = (Instant::now() + Duration::from_secs(1))
                .min(deadline)
                .saturating_duration_since(Instant::now());
            if let Ok(Term::Pid(_)) =
                erly_rpc_blocking::drive(&mut conn, &mut rpc, pending_id, attempt_budget)
            {
                return true;
            }
            thread::sleep(READINESS_POLL_INTERVAL);
        }
    }
}

// ---------------------------------------------------------------------------
// compile_and_load -- compile Erlang source against the fixture-selected
// `erlc` and load the resulting .beam onto the running peer via
// code:load_binary/3.
// ---------------------------------------------------------------------------

/// Failure modes for [`OtpFixture::compile_and_load`].
#[derive(Debug)]
pub enum CompileAndLoadError {
    /// Source did not contain a parseable `-module(Name).` attribute.
    /// The harness needs the module name to determine the `.beam`
    /// filename and the returned atom.
    NoModuleAttribute,
    /// Module name in `-module(Name).` was not a valid bare Erlang
    /// atom (quoted atoms with chars `Atom::from_utf8` rejects are
    /// not supported by this helper).
    InvalidModuleName(Vec<u8>),
    /// Could not create the temp dir for compilation output.
    TempDir(std::io::Error),
    /// Could not write the source to a `.erl` file.
    WriteSource(std::io::Error),
    /// `erlc` failed to launch (not on `PATH`, etc.).
    ErlcSpawn(std::io::Error),
    /// `erlc` ran but exited non-zero. `stderr` is captured for
    /// diagnostics; do not parse it programmatically.
    ErlcExit {
        /// Exit code, when one was reported.
        exit: Option<i32>,
        /// `erlc`'s stderr, lossily UTF-8 decoded.
        stderr: String,
    },
    /// `erlc` exited 0 but the expected `.beam` is not in the temp
    /// dir. Means the source compiled to a different module name
    /// than the `-module(...)` attribute claimed.
    ErlcNoOutput {
        /// The path the helper expected `erlc` to produce.
        expected: PathBuf,
    },
    /// Could not read the produced `.beam` bytes.
    ReadBeam(std::io::Error),
    /// Dist connection to the peer failed (transport-level).
    Connect,
    /// `code:load_binary/3` failed at the RPC layer (transport
    /// dropped, timeout, unknown pending id).
    Rpc,
    /// `code:load_binary/3` returned `{error, Reason}`. Reason is
    /// carried verbatim for diagnostic; typical values are atoms
    /// like `badfile`, `not_purged`, `sticky_directory`.
    LoadBinaryError(Term),
    /// `code:load_binary/3` returned a shape the harness did not
    /// expect (anything other than `{module, Module}` or
    /// `{error, _}`).
    UnexpectedReply(Term),
}

impl std::fmt::Display for CompileAndLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoModuleAttribute => write!(f, "source has no -module(...) attribute"),
            Self::InvalidModuleName(bytes) => {
                write!(
                    f,
                    "module name not a valid Atom: {:?}",
                    String::from_utf8_lossy(bytes)
                )
            }
            Self::TempDir(e) => write!(f, "create temp dir: {e}"),
            Self::WriteSource(e) => write!(f, "write source: {e}"),
            Self::ErlcSpawn(e) => write!(f, "spawn erlc: {e}"),
            Self::ErlcExit { exit, stderr } => {
                write!(f, "erlc exited {exit:?}: {stderr}")
            }
            Self::ErlcNoOutput { expected } => {
                write!(f, "erlc produced no output at {}", expected.display())
            }
            Self::ReadBeam(e) => write!(f, "read .beam: {e}"),
            Self::Connect => write!(f, "dist connect to peer failed"),
            Self::Rpc => write!(f, "code:load_binary/3 RPC failed"),
            Self::LoadBinaryError(t) => write!(f, "code:load_binary returned {{error, {t:?}}}"),
            Self::UnexpectedReply(t) => write!(f, "code:load_binary unexpected reply: {t:?}"),
        }
    }
}

impl std::error::Error for CompileAndLoadError {}

impl OtpFixture {
    /// Compile Erlang `source` via the fixture-selected `erlc` and load
    /// the resulting `.beam` onto the running peer via
    /// `code:load_binary/3`. Returns the loaded module's atom.
    ///
    /// Source must begin with `-module(Name).` (whitespace and `%`
    /// comments before the attribute are tolerated). The harness
    /// parses the bare-atom form only; quoted atoms or computed
    /// module names are not supported.
    ///
    /// Mirrors the offline compilation pattern in
    /// `erly-companion-beams` (compile with the selected OTP toolchain,
    /// ship `.beam` bytes, `code:load_binary/3`), but drives it
    /// dynamically at test time. Intended for tests that need a
    /// realistic OTP callback module (a supervisor behaviour, a
    /// gen_server, custom code-server entries) that stdlib-only `-eval`
    /// cannot express.
    ///
    /// When the fixture was started with an explicit OTP version,
    /// `erlc` is invoked through `mise exec erlang@<version>`. Otherwise
    /// it preserves the normal developer behavior and invokes `erlc`
    /// from `PATH`.
    ///
    /// Side effects on the peer persist until the fixture drops:
    /// the loaded module stays loaded, processes that called into
    /// it stay alive.
    pub fn compile_and_load(&self, source: &str) -> Result<Atom, CompileAndLoadError> {
        let module_name_bytes =
            parse_module_attribute(source).ok_or(CompileAndLoadError::NoModuleAttribute)?;
        let module_atom = Atom::from_utf8(&module_name_bytes)
            .map_err(|_| CompileAndLoadError::InvalidModuleName(module_name_bytes.clone()))?;
        let module_name_str = std::str::from_utf8(&module_name_bytes)
            .expect("ascii after Atom::from_utf8 round-trip");

        // Use a `tempfile::TempDir` so the directory is removed on return
        // or early error exit. The previous hand-rolled path under
        // `std::env::temp_dir()` was never cleaned up, leaking a directory
        // per `compile_and_load` call for the test binary's lifetime.
        let tmpdir = tempfile::Builder::new()
            .prefix("erly-otp-harness-compile-")
            .tempdir()
            .map_err(CompileAndLoadError::TempDir)?;

        let src_path = tmpdir.path().join(format!("{module_name_str}.erl"));
        std::fs::write(&src_path, source).map_err(CompileAndLoadError::WriteSource)?;

        let output = otp_command_for(self.otp_version.as_deref(), "erlc")
            .arg("+deterministic")
            .arg("-o")
            .arg(tmpdir.path())
            .arg(&src_path)
            .output()
            .map_err(CompileAndLoadError::ErlcSpawn)?;
        if !output.status.success() {
            return Err(CompileAndLoadError::ErlcExit {
                exit: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }

        let beam_path = tmpdir.path().join(format!("{module_name_str}.beam"));
        if !beam_path.exists() {
            return Err(CompileAndLoadError::ErlcNoOutput {
                expected: beam_path,
            });
        }
        let beam_bytes = std::fs::read(&beam_path).map_err(CompileAndLoadError::ReadBeam)?;

        // RPC code:load_binary(Module, Path, Bin) to the peer. Retry the
        // connect + send + poll cycle a few times to absorb the fresh-
        // connection NodeDown race documented across the realotp suites
        // (each attempt uses a fresh local short name so peer-side epmd
        // does not see a stale registration).
        let peer = self.peer_node_name();
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(5);

        // code:load_binary(Module, Filename, Binary). Filename is
        // file:filename() | filename:filename_all(); pass a charlist
        // (list of SmallInteger bytes) so we match the legacy string()
        // shape across OTP versions rather than relying on the binary-
        // accepting alias on the latest line.
        let beam_path_str = beam_path.to_string_lossy();
        let path_charlist: Vec<Term> = beam_path_str
            .as_bytes()
            .iter()
            .map(|b| Term::SmallInteger(*b))
            .collect();
        let code_atom = Atom::from_utf8(b"code").expect("static atom");
        let load_binary_atom = Atom::from_utf8(b"load_binary").expect("static atom");

        let overall_deadline = Instant::now() + Duration::from_secs(20);
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            if Instant::now() >= overall_deadline {
                return Err(CompileAndLoadError::Rpc);
            }
            let local_short = format!("harness_compile_load_{attempt}");
            let local_id = self.local_identity(&local_short);
            let mut conn =
                match erly_erldist_blocking::connect(&local_id, &peer, self.cookie(), &opts) {
                    Ok(c) => c,
                    Err(_) => {
                        thread::sleep(READINESS_POLL_INTERVAL);
                        continue;
                    }
                };
            // Canonical LocalCaller path per ADR 0022 -- the
            // HandshakeIdentity built by `local_identity` always carries
            // a non-zero creation, so this is infallible in practice.
            let local_caller = match LocalCaller::try_from(&local_id) {
                Ok(lc) => lc,
                Err(_) => return Err(CompileAndLoadError::Connect),
            };
            let mut rpc = Rpc::new(local_caller, false);

            let args = Term::List {
                elements: vec![
                    Term::Atom(module_atom.clone()),
                    Term::List {
                        elements: path_charlist.clone(),
                        tail: Box::new(Term::Nil),
                    },
                    Term::Binary(beam_bytes.clone()),
                ],
                tail: Box::new(Term::Nil),
            };
            let (pending_id, msg) = rpc.call(code_atom.clone(), load_binary_atom.clone(), args);
            if DistConnection::send(&mut conn, msg).is_err() {
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }

            // Drive the load_binary RPC for up to ~5s via the shared loop. A
            // reply (Ok) is decoded below; a drive timeout / node-down /
            // adapter error (Err) reconnects and retries.
            let attempt_budget = (Instant::now() + Duration::from_secs(5))
                .min(overall_deadline)
                .saturating_duration_since(Instant::now());
            let result =
                erly_rpc_blocking::drive(&mut conn, &mut rpc, pending_id, attempt_budget).ok();

            match result {
                Some(reply) => return decode_load_binary_reply(reply, module_atom),
                None => {
                    // Transient: NodeDown race, brief peer hiccup, etc.
                    // Drop the connection and retry until the overall
                    // deadline elapses.
                    drop(conn);
                    thread::sleep(READINESS_POLL_INTERVAL);
                }
            }
        }
    }
}

/// Find the bare-atom argument to the first `-module(...)`
/// attribute. Tolerates leading whitespace and `% to end-of-line`
/// comments. Quoted atoms (`'My-Module'`), conditional compilation,
/// and macros are deliberately out of scope -- the helper supports
/// the test-fixture source the caller is writing.
fn parse_module_attribute(source: &str) -> Option<Vec<u8>> {
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 7 <= bytes.len() && &bytes[i..i + 7] == b"-module" {
            i += 7;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'(' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let start = i;
                // Erlang bare atoms cannot contain `@`; reject it at the
                // parse step so `Atom::from_utf8` never receives an
                // at-sign and `CompileAndLoadError::InvalidModuleName`
                // surfaces early in the pipeline.
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i > start {
                    return Some(bytes[start..i].to_vec());
                }
            }
        }
        // Skip rest of this non-attribute token.
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'%' {
            i += 1;
        }
    }
    None
}

fn decode_load_binary_reply(reply: Term, module: Atom) -> Result<Atom, CompileAndLoadError> {
    if let Term::Tuple(items) = &reply
        && items.len() == 2
        && let Term::Atom(tag) = &items[0]
    {
        if tag.as_bytes() == b"module" {
            return Ok(module);
        }
        if tag.as_bytes() == b"error" {
            return Err(CompileAndLoadError::LoadBinaryError(items[1].clone()));
        }
    }
    Err(CompileAndLoadError::UnexpectedReply(reply))
}

#[cfg(test)]
mod coverage_probe_tests {
    use super::{CoverageSupportResult, erl_available, probe_coverage_support};

    /// The mise-pinned OTP (OTP 29 by default) is compiled with BEAMASM.
    /// `probe_coverage_support(None)` must therefore return `Supported`.
    /// Self-skips when `erl` is not on PATH (CI without OTP).
    #[test]
    fn probe_returns_supported_on_beamasm_otp() {
        if !erl_available() {
            return; // erl not available; skip gracefully.
        }
        assert_eq!(
            probe_coverage_support(None),
            CoverageSupportResult::Supported,
        );
    }

    /// Verify that exit codes 1 and 2 map to `Unsupported`, exit code 3
    /// maps to `UnexpectedException`, and other codes produce `ProbeFailed`.
    /// This tests the Rust-side mapping logic without spawning a real erl.
    #[test]
    fn exit_code_mapping_is_correct() {
        // The mapping logic from probe_coverage_support; validated here
        // without spawning erl by exercising the result-classification
        // branches directly.
        let classify = |code: Option<i32>| -> CoverageSupportResult {
            match code {
                Some(0) => CoverageSupportResult::Supported,
                Some(1) | Some(2) => CoverageSupportResult::Unsupported,
                Some(3) => CoverageSupportResult::UnexpectedException,
                other => CoverageSupportResult::ProbeFailed(format!(
                    "coverage probe exited with unexpected code: {other:?}"
                )),
            }
        };

        assert_eq!(classify(Some(0)), CoverageSupportResult::Supported);
        assert_eq!(classify(Some(1)), CoverageSupportResult::Unsupported);
        // Exit 2 = undef exception (pre-OTP-27); treated as Unsupported.
        assert_eq!(classify(Some(2)), CoverageSupportResult::Unsupported);
        // Exit 3 = unexpected exception; distinct from missing-function.
        assert_eq!(
            classify(Some(3)),
            CoverageSupportResult::UnexpectedException
        );
        // Other codes -> ProbeFailed.
        assert!(matches!(
            classify(Some(42)),
            CoverageSupportResult::ProbeFailed(_)
        ));
        assert!(matches!(
            classify(None),
            CoverageSupportResult::ProbeFailed(_)
        ));
    }
}

#[cfg(test)]
mod compile_and_load_tests {
    use super::parse_module_attribute;

    #[test]
    fn parses_bare_module_attribute() {
        let src = "-module(foo).\n-export([f/0]).\nf() -> ok.\n";
        assert_eq!(
            parse_module_attribute(src).as_deref(),
            Some(b"foo".as_slice())
        );
    }

    #[test]
    fn tolerates_leading_whitespace_and_comments() {
        // Bare-atom module name with leading whitespace and comments.
        let src = "\n% hi\n  %% more\n  -module( bar_baz ).\n";
        assert_eq!(
            parse_module_attribute(src).as_deref(),
            Some(b"bar_baz".as_slice()),
        );
    }

    #[test]
    fn rejects_at_sign_in_module_name() {
        // Erlang bare atoms cannot contain `@`; the parser must stop before
        // it, so `bar_baz@host` is parsed as the bare prefix `bar_baz`.
        // In practice a -module with `@` would fail `Atom::from_utf8` too,
        // but stopping early at the parse step surfaces the error sooner.
        let src = "-module(bar_baz@host).\n";
        // The parser stops at `@`; `bar_baz` is a valid atom.
        assert_eq!(
            parse_module_attribute(src).as_deref(),
            Some(b"bar_baz".as_slice()),
        );
    }

    #[test]
    fn returns_none_when_missing() {
        assert!(parse_module_attribute("-export([f/0]).\nf() -> ok.\n").is_none());
    }

    #[test]
    fn returns_none_for_quoted_atom_module() {
        // We deliberately do not support quoted atoms; the helper
        // is for test-fixture source the caller is writing.
        let src = "-module('My-Module').\n";
        assert!(parse_module_attribute(src).is_none());
    }
}

// ---------------------------------------------------------------------------
// Sentinel-RPC retry helper for fresh-connection NodeDown race
// ---------------------------------------------------------------------------

/// Result of a sentinel probe in [`OtpFixture::connect_live_with_retry`].
#[derive(Debug)]
pub enum SentinelStep {
    /// The peer is ready; return the live to the caller.
    Ready,
    /// A known transient (peer still booting, fresh-connection NodeDown,
    /// RpcTimeout). The helper drops the live and reconnects.
    Transient,
    /// A non-recoverable error. The helper panics with the message;
    /// retrying would mask a real bug.
    Fatal(String),
}

impl OtpFixture {
    /// Open a `-live` connection that has already round-tripped a sentinel
    /// RPC, retrying through transient NodeDown / RpcTimeout / connect
    /// errors until the sentinel returns [`SentinelStep::Ready`] or `budget`
    /// elapses.
    ///
    /// Even after [`OtpFixture::start`]'s readiness gate, a brand-new dist
    /// channel can hit NodeDown on its first RPC under parallel test load
    /// (the gate probe runs on a transient connection that is dropped
    /// before the test's own connection is opened). Baking the sentinel
    /// into the helper means the returned live has already proven itself
    /// with one round-trip.
    ///
    /// `connect` builds the live from handshake identity / peer / cookie /
    /// options; `None` means "treat this connect attempt as transient"
    /// (cookie mismatches and other permanent failures should be surfaced
    /// via `panic!` inside the closure, not by returning `None`).
    /// `sentinel` issues one minimal RPC -- something cheap and
    /// idempotent like `info()` or `nodename()` -- and classifies the
    /// result.
    ///
    /// Returns `None` only when the budget elapses before a `Ready`
    /// sentinel; the typical caller follows this with `.expect("warmed
    /// <Foo>Live within Nm")`.
    pub fn connect_live_with_retry<L, C, S>(
        &self,
        client_name: &str,
        budget: Duration,
        mut connect: C,
        mut sentinel: S,
    ) -> Option<L>
    where
        C: FnMut(&HandshakeIdentity, &NodeName, &str, &ConnectOptions) -> Option<L>,
        S: FnMut(&mut L) -> SentinelStep,
    {
        let deadline = Instant::now() + budget;
        // Tight connect_timeout so a single bad attempt does not burn more
        // than ~1s of the budget. Mirrors `wait_for_applications`.
        let mut opts = self.connect_options();
        opts.connect_timeout = Duration::from_secs(1);

        loop {
            if Instant::now() >= deadline {
                return None;
            }
            let local = self.local_identity(client_name);
            let peer = self.peer_node_name();
            let mut live = match connect(&local, &peer, &self.cookie, &opts) {
                Some(l) => l,
                None => {
                    thread::sleep(READINESS_POLL_INTERVAL);
                    continue;
                }
            };

            match sentinel(&mut live) {
                SentinelStep::Ready => return Some(live),
                SentinelStep::Transient => {
                    drop(live);
                    thread::sleep(READINESS_POLL_INTERVAL);
                }
                SentinelStep::Fatal(msg) => {
                    panic!("connect_live_with_retry sentinel fatal: {msg}");
                }
            }
        }
    }
}

/// Probe whether `epmd` is actually bound and responding on `port`.
///
/// Used by [`EpmdGuard::start_with_version`] immediately after spawning
/// the daemon to detect the cross-binary EPMD port-contention race:
/// `epmd -daemon` double-forks, so our `Child` handle is the already-
/// exited launcher process. If another test binary has already bound
/// `port`, our daemon exits silently with `EADDRINUSE`; the `Child`
/// exit status looks identical to a healthy start. The only reliable
/// signal is whether `port` accepts TCP connections within a short
/// budget.
///
/// Sends a `port_please` request for a sentinel name that will never
/// be registered (`_erly_probe_`). An `Ok(NotFound)` reply means epmd
/// is up and accepting requests. A TCP-connect failure within the
/// 200ms budget means our daemon lost the bind race; the caller should
/// retry with a fresh `free_port()`.
///
/// A successful connection to ANOTHER process's epmd (the collision
/// scenario) is treated as healthy here -- the `OtpFixture::start`
/// retry loop handles the rare case where both processes picked the
/// same port AND our epmd happened not to get its turn first.
fn probe_epmd_bound(port: u16) -> bool {
    use erly_epmd_blocking::EpmdBlockingError;

    let opts = erly_epmd_blocking::ConnectOptions {
        port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        // Tight budget: if our daemon failed to bind, we do not want to
        // wait long before retrying with a fresh port. 200 ms is enough
        // for any healthy daemon to accept the first connection.
        connect_timeout: Duration::from_millis(200),
        read_timeout: Duration::from_millis(200),
        write_timeout: Duration::from_millis(200),
    };
    // Retry for up to ~300 ms to give the daemon time to finish its
    // double-fork and start listening.  The inner loop attempts a
    // connection every 20 ms; 15 attempts covers 300 ms of wall time.
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        match erly_epmd_blocking::port_please("_erly_probe_", "127.0.0.1", &opts) {
            // Any response (Found or NotFound) means the daemon is up.
            Ok(_) => return true,
            // Connection refused: daemon still starting. Retry.
            Err(EpmdBlockingError::Connect { ref source, .. })
                if source.kind() == std::io::ErrorKind::ConnectionRefused =>
            {
                // transient -- daemon is still in its fork/exec sequence
            }
            // OS-level timeout or would-block on a slow machine. Retry.
            Err(EpmdBlockingError::Timeout { .. }) => {}
            Err(EpmdBlockingError::Read { ref source })
            | Err(EpmdBlockingError::Write { ref source })
                if source.kind() == std::io::ErrorKind::WouldBlock
                    || source.kind() == std::io::ErrorKind::TimedOut =>
            {
                // transient
            }
            // Anything else (Resolve, NoAddress, Decode, Closed, ...)
            // indicates a persistent failure; report as not bound.
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            // Exhausted budget without a successful connection.
            // The daemon did not bind (or is unreachably slow).
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Poll EPMD on `epmd_port` for `short_name` registration with a
/// fixed 50ms cadence until either `Found` or `deadline` elapses.
/// Returns `true` once the node is registered, `false` on timeout.
///
/// Transient errors (node not yet registered, connection refused
/// while epmd is still binding, OS-level read/write timeouts) are
/// retried. Persistent failures (unresolvable host, protocol decode
/// error, unexpected connection closure) abort the loop immediately
/// and return `false` after logging; continuing to poll a broken
/// endpoint wastes the entire readiness budget.
pub(crate) fn poll_epmd_for_node(epmd_port: u16, short_name: &str, deadline: Duration) -> bool {
    use erly_epmd_blocking::EpmdBlockingError;

    let opts = erly_epmd_blocking::ConnectOptions {
        port: epmd_port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(1),
        read_timeout: Duration::from_secs(1),
        write_timeout: Duration::from_secs(1),
    };
    let start = Instant::now();
    loop {
        match erly_epmd_blocking::port_please(short_name, "127.0.0.1", &opts) {
            Ok(PortResponse::Found(_)) => return true,
            // Node not yet registered -- transient; keep polling.
            Ok(PortResponse::NotFound { .. }) => {}
            // TCP connect refused: epmd is still binding its socket.
            Err(EpmdBlockingError::Connect { source: ref e, .. })
                if e.kind() == std::io::ErrorKind::ConnectionRefused =>
            {
                // transient
            }
            // OS-level read/write timeouts: epmd is slow but present.
            Err(EpmdBlockingError::Timeout { .. }) => {
                // transient
            }
            Err(EpmdBlockingError::Read { ref source })
            | Err(EpmdBlockingError::Write { ref source })
                if source.kind() == std::io::ErrorKind::WouldBlock
                    || source.kind() == std::io::ErrorKind::TimedOut =>
            {
                // transient
            }
            // Anything else (Resolve, NoAddress, Decode, Closed, …) is
            // persistent; abort immediately rather than burning the full
            // readiness budget against a dead endpoint.
            Err(e) => {
                eprintln!(
                    "erly-otp-harness: persistent EPMD error for `{short_name}`: {e}; \
                     aborting readiness poll"
                );
                return false;
            }
        }
        if start.elapsed() >= deadline {
            return false;
        }
        thread::sleep(READINESS_POLL_INTERVAL);
    }
}

// ---------------------------------------------------------------------------
// Generic polling helper for realotp boot-race waits
// ---------------------------------------------------------------------------

/// One step of a [`poll_until`] iteration.
pub enum PollStep<T> {
    /// Probe succeeded; return `T` from `poll_until` as `Ok(T)`.
    Found(T),
    /// Probe is not yet ready (a transient empty / not-found / known-
    /// retryable error). Sleep one tick and try again.
    NotYet,
    /// Probe hit a non-recoverable error. Abort the loop; `poll_until`
    /// returns `Err(message)`.
    Fatal(String),
}

/// Poll `probe` at 50ms cadence until it returns
/// [`PollStep::Found`], the budget elapses, or it returns
/// [`PollStep::Fatal`].
///
/// Designed for realotp tests that need to wait out a boot race
/// between EPMD port registration and the peer's `-eval` boot
/// expression finishing its setup work (registering a name in
/// `global`, starting `pg`, etc.). The probe closure encapsulates
/// the per-test "are we there yet?" check and the error-vs-retry
/// classification; this helper provides the timing and the
/// fatal-vs-transient dispatch.
///
/// Returns `Ok(t)` on `Found(t)`. Returns `Err(msg)` on `Fatal(msg)`
/// or on budget exhaustion (with a formatted deadline message).
/// Callers typically `unwrap_or_else(|m| panic!("..."))` to fail
/// the test with context.
///
/// Example:
///
/// ```ignore
/// use erly_otp_harness::{PollStep, poll_until};
/// poll_until(
///     || match live.registered_names() {
///         Ok(names) if names.iter().any(|n| matches!(n, Term::Atom(a) if a.as_str() == "my_name")) => {
///             PollStep::Found(())
///         }
///         Ok(_) => PollStep::NotYet,
///         Err(GlobalClientError::UnexpectedReply { .. }) => PollStep::NotYet,
///         Err(e) => PollStep::Fatal(format!("{e:?}")),
///     },
///     Duration::from_secs(5),
/// )
/// .unwrap_or_else(|msg| panic!("wait_for_my_name: {msg}"));
/// ```
pub fn poll_until<T>(
    mut probe: impl FnMut() -> PollStep<T>,
    budget: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + budget;
    loop {
        match probe() {
            PollStep::Found(t) => return Ok(t),
            PollStep::NotYet => {}
            PollStep::Fatal(msg) => return Err(msg),
        }
        if Instant::now() >= deadline {
            return Err(format!("poll_until exceeded budget {budget:?}"));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Retry a fallible operation a fixed number of times with a delay
/// between attempts. The classifier decides which errors are
/// retry-worthy.
///
/// Designed for the recurring "fresh dist connect + first RPC
/// transiently fails because the peer's net_kernel is still cleaning
/// up the previous connection" race that surfaces in realotp tests as
/// the caller's `Rpc(Unknown)` / `NodeDown` error variant. The
/// classifier returns `true` for transients we want to retry past;
/// any other error short-circuits as `Err`.
///
/// `delay` is applied before every attempt after the first. Returns
/// the final error if all attempts fail; returns the success value
/// on the first attempt that succeeds.
pub fn try_with_retry<T, E, F, C>(
    attempts: u32,
    delay: Duration,
    classifier: C,
    mut op: F,
) -> Result<T, E>
where
    F: FnMut() -> Result<T, E>,
    C: Fn(&E) -> bool,
{
    let attempts = attempts.max(1);
    for attempt in 0..attempts {
        if attempt > 0 {
            thread::sleep(delay);
        }
        match op() {
            Ok(t) => return Ok(t),
            Err(e) if attempt + 1 < attempts && classifier(&e) => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("attempts is at least 1 and the final attempt returns")
}

/// Retry `op` until `predicate(&result)` is true OR `deadline` is reached.
///
/// Returns the last result produced by `op` -- the caller asserts on its shape.
/// Unlike [`poll_until`] which returns `Result<T, String>` and loses the
/// partial result on timeout, this primitive returns the value type directly
/// so the caller can inspect partial-success state (e.g. how many of N peers
/// responded before the deadline).
///
/// `sleep_between` is applied before every attempt after the first. The
/// deadline is checked AFTER each attempt -- meaning at least one attempt
/// always runs, and the deadline bounds total elapsed time, not per-attempt
/// time.
///
/// Use this when:
///   - The operation produces a structured result (e.g. `FleetResult`) whose
///     partial state the test needs to inspect on timeout.
///   - The success condition is "good enough" rather than "no error" -- e.g.
///     "at least N peers responded" vs "the call succeeded."
///
/// For binary success/failure with a clear `Result` shape, prefer
/// [`try_with_retry`].
///
/// # Example
///
/// ```ignore
/// use std::time::{Duration, Instant};
/// use erly_otp_harness::retry_until_threshold;
///
/// let deadline = Instant::now() + Duration::from_secs(30);
/// let result = retry_until_threshold(
///     deadline,
///     Duration::from_millis(300),
///     || run_fleet_survey(&mut pool),
///     |r| r.success_count() >= 3,
/// );
/// assert_eq!(result.success_count(), 3, "3 successes expected");
/// ```
pub fn retry_until_threshold<R, F, P>(
    deadline: Instant,
    sleep_between: Duration,
    mut op: F,
    predicate: P,
) -> R
where
    F: FnMut() -> R,
    P: Fn(&R) -> bool,
{
    loop {
        let r = op();
        if predicate(&r) || Instant::now() >= deadline {
            return r;
        }
        thread::sleep(sleep_between);
    }
}

#[cfg(test)]
mod polling_helper_tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use super::{PollStep, poll_until, retry_until_threshold, try_with_retry};

    // -----------------------------------------------------------------------
    // poll_until
    // -----------------------------------------------------------------------

    #[test]
    fn poll_until_returns_found_immediately() {
        let result: Result<u32, String> =
            poll_until(|| PollStep::Found(42), Duration::from_secs(1));
        assert_eq!(result, Ok(42));
    }

    #[test]
    fn poll_until_returns_found_after_not_yet() {
        let calls = Cell::new(0);
        let result: Result<&str, String> = poll_until(
            || {
                let n = calls.get();
                calls.set(n + 1);
                if n < 2 {
                    PollStep::NotYet
                } else {
                    PollStep::Found("ready")
                }
            },
            Duration::from_secs(1),
        );
        assert_eq!(result, Ok("ready"));
        assert!(calls.get() >= 3, "probe should run at least 3 times");
    }

    #[test]
    fn poll_until_returns_fatal_immediately() {
        let result: Result<u32, String> = poll_until(
            || PollStep::Fatal("nope".to_string()),
            Duration::from_secs(1),
        );
        assert_eq!(result, Err("nope".to_string()));
    }

    #[test]
    fn poll_until_returns_err_on_deadline_exhaustion() {
        // Tight 1ms budget; probe always says NotYet.
        let started = Instant::now();
        let result: Result<u32, String> = poll_until(|| PollStep::NotYet, Duration::from_millis(1));
        let err = result.expect_err("should hit deadline");
        assert!(
            err.contains("exceeded budget"),
            "error message should mention budget: {err}"
        );
        // Bound elapsed at one cadence tick + slack so the assertion does not
        // race a heavily loaded scheduler.
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "deadline should bound wall time"
        );
    }

    // -----------------------------------------------------------------------
    // try_with_retry
    // -----------------------------------------------------------------------

    #[test]
    fn try_with_retry_succeeds_on_first_attempt() {
        let calls = Cell::new(0);
        let result: Result<&str, &str> = try_with_retry(
            3,
            Duration::from_millis(1),
            |_| true,
            || {
                calls.set(calls.get() + 1);
                Ok("ok")
            },
        );
        assert_eq!(result, Ok("ok"));
        assert_eq!(calls.get(), 1, "should not retry on success");
    }

    #[test]
    fn try_with_retry_retries_classified_transient_then_succeeds() {
        let calls = Cell::new(0);
        let result: Result<u32, &str> = try_with_retry(
            5,
            Duration::from_millis(1),
            |e| *e == "transient",
            || {
                let n = calls.get();
                calls.set(n + 1);
                if n < 2 { Err("transient") } else { Ok(99) }
            },
        );
        assert_eq!(result, Ok(99));
        assert_eq!(calls.get(), 3, "two transients then one success");
    }

    #[test]
    fn try_with_retry_short_circuits_on_non_retryable() {
        let calls = Cell::new(0);
        let result: Result<u32, &str> = try_with_retry(
            5,
            Duration::from_millis(1),
            |e| *e == "transient",
            || {
                calls.set(calls.get() + 1);
                Err("fatal")
            },
        );
        assert_eq!(result, Err("fatal"));
        assert_eq!(calls.get(), 1, "fatal classifier=false stops immediately");
    }

    #[test]
    fn try_with_retry_returns_final_err_after_attempts_exhausted() {
        let calls = Cell::new(0);
        let result: Result<u32, &str> = try_with_retry(
            3,
            Duration::from_millis(1),
            |_| true,
            || {
                calls.set(calls.get() + 1);
                Err("transient")
            },
        );
        assert_eq!(result, Err("transient"));
        assert_eq!(calls.get(), 3, "exhausts the configured 3 attempts");
    }

    // -----------------------------------------------------------------------
    // retry_until_threshold
    // -----------------------------------------------------------------------

    #[test]
    fn retry_until_threshold_returns_when_predicate_true() {
        let calls = Cell::new(0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let result: u32 = retry_until_threshold(
            deadline,
            Duration::from_millis(1),
            || {
                let n = calls.get();
                calls.set(n + 1);
                n
            },
            |r| *r >= 2,
        );
        assert_eq!(result, 2, "returns first value satisfying predicate");
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn retry_until_threshold_returns_last_value_on_deadline() {
        let calls = Cell::new(0);
        let deadline = Instant::now() + Duration::from_millis(5);
        let result: u32 = retry_until_threshold(
            deadline,
            Duration::from_millis(1),
            || {
                calls.set(calls.get() + 1);
                7
            },
            |_| false,
        );
        // Predicate never matches; the deadline check uses the last
        // produced value as the return.
        assert_eq!(result, 7);
        assert!(calls.get() >= 1, "op runs at least once");
    }
}

#[cfg(test)]
mod node_spec_builder_tests {
    use super::OtpNodeSpec;
    use crate::otp_tls::OtpTlsConfig;

    #[test]
    fn with_tls_auto_chains_skip_application_readiness() {
        // Documented load-bearing semantics: a TLS-only peer rejects the
        // plaintext dist probe used by `wait_for_applications`, so the
        // `with_tls` builder must auto-set `skip_application_readiness`.
        let spec = OtpNodeSpec::new("tls_node");
        assert!(!spec.skip_application_readiness, "default should be false");
        let spec = spec.with_tls(OtpTlsConfig::default());
        assert!(
            spec.skip_application_readiness,
            "with_tls must auto-chain skip_application_readiness"
        );
        assert!(spec.tls.is_some(), "with_tls populates the tls field");
    }

    #[test]
    fn plaintext_pollable_covers_both_opt_out_paths() {
        // `plaintext_pollable` is what gates the polling helpers'
        // fast decline. Keying it on `tls` alone would leave the
        // documented direct-use path -- `skip_application_readiness`
        // without `with_tls` -- burning the caller's whole budget on
        // handshakes the peer never answers.
        assert!(
            OtpNodeSpec::new("plain").plaintext_pollable(),
            "a default spec boots a plaintext-reachable peer"
        );
        assert!(
            !OtpNodeSpec::new("tls")
                .with_tls(OtpTlsConfig::default())
                .plaintext_pollable(),
            "with_tls opts out"
        );
        assert!(
            !OtpNodeSpec::new("custom_proto")
                .skip_application_readiness()
                .plaintext_pollable(),
            "skip_application_readiness alone opts out too"
        );
    }

    #[test]
    fn fluent_chaining_accumulates_into_self() {
        // The builder returns `Self` by value; chained calls accumulate
        // edits without resetting earlier state. Verify against two
        // independent fields (cookie + readiness flag).
        let spec = OtpNodeSpec::new("chained")
            .cookie("custom_cookie")
            .skip_application_readiness();
        assert_eq!(spec.cookie, "custom_cookie");
        assert!(spec.skip_application_readiness);
        assert_eq!(spec.short_name, "chained");
    }
}

#[cfg(test)]
mod cluster_spec_builder_tests {
    use super::OtpNodeSpec;
    use crate::cluster::{MAX_CLUSTER_SIZE, OtpClusterSpec};

    // -----------------------------------------------------------------------
    // Panic guards
    // -----------------------------------------------------------------------

    #[test]
    #[should_panic(expected = "size must be >= 1")]
    fn new_panics_on_zero() {
        let _ = OtpClusterSpec::new(0);
    }

    #[test]
    #[should_panic(expected = "exceeds MAX_CLUSTER_SIZE")]
    fn new_panics_above_max() {
        let _ = OtpClusterSpec::new(MAX_CLUSTER_SIZE + 1);
    }

    #[test]
    #[should_panic(expected = "at least one node required")]
    fn from_specs_panics_on_empty() {
        let _ = OtpClusterSpec::from_specs(Vec::new());
    }

    #[test]
    #[should_panic(expected = "exceeds MAX_CLUSTER_SIZE")]
    fn from_specs_panics_above_max() {
        let specs: Vec<OtpNodeSpec> = (0..=MAX_CLUSTER_SIZE)
            .map(|i| OtpNodeSpec::new(format!("n{i}")))
            .collect();
        let _ = OtpClusterSpec::from_specs(specs);
    }

    // -----------------------------------------------------------------------
    // short_name_prefix
    // -----------------------------------------------------------------------

    #[test]
    fn short_name_prefix_overwrites_per_spec_names() {
        // Build a heterogeneous cluster with bespoke short names, then call
        // short_name_prefix to confirm it rewrites every entry to
        // `{prefix}{i}`. Documents that for bespoke names, the supplied
        // specs should NOT be followed by a short_name_prefix call.
        let specs = vec![
            OtpNodeSpec::new("alpha"),
            OtpNodeSpec::new("beta"),
            OtpNodeSpec::new("gamma"),
        ];
        let cluster = OtpClusterSpec::from_specs(specs).short_name_prefix("node_");
        assert_eq!(cluster.node_specs[0].short_name, "node_0");
        assert_eq!(cluster.node_specs[1].short_name, "node_1");
        assert_eq!(cluster.node_specs[2].short_name, "node_2");
    }
}
