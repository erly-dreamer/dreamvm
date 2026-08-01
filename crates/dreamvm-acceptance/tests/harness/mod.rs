//! OS-process orchestration support for acceptance clusters.
//!
//! The harness drives real processes and sockets: a private `epmd`, DREAM
//! daemon children, and TLS clients. Process guards clean up on drop so a
//! failing assertion does not leave daemons or an EPMD port behind.

#![allow(dead_code)]

pub mod cluster_lab;
pub mod epmd_names;
pub mod probe;
pub mod tls_client;

use std::ffi::OsString;
use std::io::{Read as _, Seek as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_acceptance::port::TcpPortReservation;
use dreamvm_acceptance::prerequisite::{require, unavailable};
use dreamvm_test_toolchain::OtpInstallation;

/// Run a child with captured output and a wall-clock budget.
///
/// Stdout and stderr are redirected to anonymous files so a chatty child cannot
/// block on a full pipe. The calling thread retains the [`Child`] handle,
/// allowing it to kill and reap the process before returning on timeout.
pub fn run_command_with_input(
    mut command: Command,
    input: &[u8],
    budget: Duration,
) -> Option<String> {
    let mut stdout = tempfile::tempfile().ok()?;
    let mut stderr = tempfile::tempfile().ok()?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout.try_clone().ok()?))
        .stderr(Stdio::from(stderr.try_clone().ok()?));
    let mut child = command.spawn().ok()?;

    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(input).is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }

    let deadline = Instant::now() + budget;
    let completed = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };

    if !completed {
        return None;
    }

    stdout.rewind().ok()?;
    stderr.rewind().ok()?;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    stdout.read_to_end(&mut stdout_bytes).ok()?;
    stderr.read_to_end(&mut stderr_bytes).ok()?;

    let mut output = String::from_utf8_lossy(&stdout_bytes).into_owned();
    output.push_str(&String::from_utf8_lossy(&stderr_bytes));
    Some(output)
}

/// The shared cluster cookie. All three daemons + any prober use this.
pub const COOKIE: &str = "g1acceptancecookie";

/// The node names, in n1/n2/n3 order. Host is `127.0.0.1` so the dist-TLS SAN
/// (`127.0.0.1` IP + `localhost` DNS) covers the SNI the dialer extracts from
/// the `name@host` node name.
pub const NODE_NAMES: [&str; 3] = ["n1@127.0.0.1", "n2@127.0.0.1", "n3@127.0.0.1"];

// ---------------------------------------------------------------------------
// Toolchain discovery and prerequisite reporting
// ---------------------------------------------------------------------------

/// Discover the OTP installation for an acceptance scenario.
///
/// Ordinary workspace runs may skip when no installation is available. The
/// strict acceptance recipe turns the same absence into a failure. Once an
/// installation is selected, callers must treat missing contents as an error.
pub fn require_otp(context: &str) -> Option<OtpInstallation> {
    match OtpInstallation::discover() {
        Ok(otp) => Some(otp),
        Err(error) => {
            unavailable(format!("{context}: {error}"));
            None
        }
    }
}

/// Resolve a required executable from an already selected OTP installation.
///
/// A selected installation missing one of its expected tools is malformed and
/// must fail rather than disguising the problem as an unavailable environment.
pub fn otp_executable(otp: &OtpInstallation, program: &str) -> PathBuf {
    otp.executable(program)
        .unwrap_or_else(|error| panic!("{error}"))
}

/// Whether `epmd` can be selected for this run.
pub fn epmd_available() -> bool {
    let Some(otp) = require_otp("epmd prerequisite") else {
        return false;
    };
    let _ = otp_executable(&otp, "epmd");
    true
}

/// Locate the release `dreamvm` binary the `just acceptance` recipe builds.
///
/// The integration test runs from the crate dir; the workspace `target/` is two
/// levels up (`crates/dreamvm-acceptance/` -> workspace root). An explicit
/// `DREAM_CLI_BIN` env var overrides (the recipe can point at the exact path).
/// Returns `None` (skip) when the binary is absent: the recipe builds it first,
/// but a bare `cargo test --cfg acceptance` without the build should skip, not
/// fail.
pub fn dream_cli_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DREAM_CLI_BIN") {
        let p = PathBuf::from(explicit);
        return p.is_file().then_some(p);
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // crates/dreamvm-acceptance -> crates -> workspace root.
    let workspace = manifest.parent()?.parent()?;
    let bin = workspace.join("target/release/dreamvm");
    bin.is_file().then_some(bin)
}

// ---------------------------------------------------------------------------
// Private EPMD
// ---------------------------------------------------------------------------

/// A private `epmd` process on an ephemeral port, killed on drop.
///
/// The harness uses an OS-assigned port and points every daemon at it through
/// `--epmd-address`, so parallel clusters do not contend for port 4369.
pub struct EpmdGuard {
    child: Child,
    epmd: PathBuf,
    port: u16,
}

impl EpmdGuard {
    /// Start a private `epmd` on an ephemeral port, waiting until it accepts
    /// connections. Returns `None` if it could not be spawned or did not come
    /// up in time.
    pub fn start() -> Option<Self> {
        let otp = require_otp("private EPMD")?;
        let epmd = otp_executable(&otp, "epmd");
        let reservation = TcpPortReservation::reserve().expect("reserve a private EPMD port");
        let port = reservation.port();
        // Keep EPMD in the foreground. `-daemon` double-forks and starts a new
        // session, leaving this `Child` attached only to the launcher. That
        // detached process survives if a test runner cancels the test binary
        // before `Drop` runs. A foreground child remains directly owned here
        // and in the test's process group.
        // Keep the port bound until every launch argument is ready, then hand it
        // directly to EPMD. The readiness poll below confirms EPMD took over.
        reservation.release();
        let mut child = Command::new(&epmd)
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if child.try_wait().ok().flatten().is_some() {
                return None;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(Self { child, epmd, port })
    }

    /// The `host:port` address string to pass to `dreamvm daemon
    /// --epmd-address`.
    pub fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// The private loopback port used by this EPMD process.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether this guard still owns the running EPMD process.
    ///
    /// This is test-only because callers normally care about the listening
    /// address, while the lifecycle regression must distinguish a foreground
    /// child from the completed launcher returned by `epmd -daemon`.
    #[cfg(test)]
    pub fn owns_running_process(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        // Best-effort: ask epmd to stop, then reap our child.
        let _ = Command::new(&self.epmd)
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// dream.toml writer
// ---------------------------------------------------------------------------

/// Write a per-node `dream.toml` carrying the node name, cookie, dist port, and
/// the `[dist]` mutual-TLS material (this node's cert/key + the shared CA).
/// Returns the file path. Lives in `dir`, which the caller (the PKI / cluster)
/// keeps alive for the run.
///
/// `code_paths`: the OTP, Elixir, and acceptance-application ebin
/// directories the daemon must add to its runtime code path so the Phoenix
/// supervision tree's modules auto-load. Empty for the dist-only cluster
/// tests; non-empty when `start_apps` includes the acceptance app.
///
/// `start_apps` lists the OTP applications the daemon runs
/// `application:ensure_all_started/1` for after boot. The cluster tests use
/// `["dream_acceptance"]` to bring the Phoenix endpoint up; the dist-only
/// tests pass an empty list.
#[allow(clippy::too_many_arguments)]
fn write_dream_toml(
    dir: &Path,
    idx: usize,
    node: &str,
    dist_port: u16,
    cert: &Path,
    key: &Path,
    ca: &Path,
    epmd_addr: &str,
    seeds: &[String],
    code_paths: &[PathBuf],
    start_apps: &[&str],
) -> PathBuf {
    let path = dir.join(format!("dream-n{}.toml", idx + 1));
    // The seed list: every OTHER node (a node does not seed itself; `dial_seeds`
    // skips self anyway, but keeping it out of the file is clearer).
    let seed_list = seeds
        .iter()
        .filter(|s| s.as_str() != node)
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut toml = format!(
        "node = \"{node}\"\n\
         cookie = \"{COOKIE}\"\n\
         \n\
         [dist]\n\
         port_min = {dist_port}\n\
         port_max = {dist_port}\n\
         epmd = \"{epmd_addr}\"\n\
         tls_cert = \"{cert}\"\n\
         tls_key = \"{key}\"\n\
         tls_ca = \"{ca}\"\n\
         tls_verify = \"mutual\"\n\
         \n\
         [cluster]\n\
         seed_nodes = [{seed_list}]\n",
        cert = cert.display(),
        key = key.display(),
        ca = ca.display(),
    );
    if !code_paths.is_empty() {
        toml.push_str("\n[code]\npaths = [");
        for (i, p) in code_paths.iter().enumerate() {
            if i > 0 {
                toml.push_str(", ");
            }
            toml.push_str(&format!("\"{}\"", p.display()));
        }
        toml.push_str("]\n");
    }
    if !start_apps.is_empty() {
        toml.push_str("\n[boot]\nstart_apps = [");
        for (i, a) in start_apps.iter().enumerate() {
            if i > 0 {
                toml.push_str(", ");
            }
            toml.push_str(&format!("\"{a}\""));
        }
        toml.push_str("]\n");
    }
    let mut f = std::fs::File::create(&path).expect("create dream.toml");
    f.write_all(toml.as_bytes()).expect("write dream.toml");
    path
}

/// Write a per-node `sys.config` carrying the Phoenix endpoint env override.
///
/// The committed `config/config.exs` sets `server: false`, so the
/// endpoint supervisor starts without the Bandit listener. The daemon ingests
/// this file via `--sys-config` BEFORE `application:ensure_all_started/1`, so
/// the override wins over the compile-time baseline -- same pattern an
/// operator uses to customize an OTP release for an environment.
///
/// The endpoint runs HTTPS only (`http: false`, `https: [...]`) using the
/// shared cluster HTTPS leaf cert and key.
fn write_sys_config(
    dir: &Path,
    idx: usize,
    https_port: u16,
    cert_pem: &Path,
    key_pem: &Path,
) -> PathBuf {
    let path = dir.join(format!("sys-n{}.config", idx + 1));
    // The cert/key paths are interpolated as Erlang strings (lists of bytes);
    // Bandit / ThousandIsland accept either binaries or strings for the
    // `:certfile` / `:keyfile` options.
    let cert_str = cert_pem.to_string_lossy();
    let key_str = key_pem.to_string_lossy();
    // Erlang term form. Atom names containing a `.` (Elixir modules) need
    // single-quoting; ASCII atoms unquoted is standard OTP shape.
    // ThousandIsland defaults to 100 acceptors per listener; for a single
    // GET probe over a 3-node cluster that's 300 acceptor-spawn rounds
    // dominating the boot budget. Five is enough for the LiveView, PubSub,
    // Presence, and rolling-reload scenarios, which open at most three
    // concurrent connections.
    let text = format!(
        "[\n  \
         {{dream_acceptance, [\n    \
           {{'Elixir.DreamAcceptanceWeb.Endpoint', [\n      \
             {{server, true}},\n      \
             {{adapter, 'Elixir.Bandit.PhoenixAdapter'}},\n      \
             {{http, false}},\n      \
             {{https, [\n        \
                {{ip, {{127, 0, 0, 1}}}},\n        \
                {{port, {https_port}}},\n        \
                {{certfile, \"{cert_str}\"}},\n        \
                {{keyfile, \"{key_str}\"}},\n        \
                {{thousand_island_options, [{{num_acceptors, 5}}]}}\n      \
             ]}},\n      \
             {{secret_key_base, <<\"acceptance-skeleton-secret-not-for-production-phase6-padding-padding\">>}},\n      \
             {{pubsub_server, 'Elixir.DreamAcceptance.PubSub'}},\n      \
             {{live_view, [{{signing_salt, <<\"acceptance\">>}}]}},\n      \
             {{url, [{{host, <<\"localhost\">>}}]}}\n    \
           ]}}\n  \
         ]}}\n\
         ].\n"
    );
    let mut f = std::fs::File::create(&path).expect("create sys.config");
    f.write_all(text.as_bytes()).expect("write sys.config");
    path
}

/// Whether `127.0.0.1:port` accepts a TCP connection within `timeout` (polled).
/// A live daemon's dist port is connectable; a `kill -9`'d node's port refuses.
/// Polls so a survivor that is briefly busy is not mis-read as down, and so a
/// just-killed node's port is given a moment to actually close.
pub fn tcp_connectable(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + timeout;
    loop {
        let ok = TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok();
        if ok {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// An OS-assigned free TCP port (the dist listen port for a daemon).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

// ---------------------------------------------------------------------------
// Daemon guard
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct DaemonLaunch {
    args: Vec<OsString>,
}

impl DaemonLaunch {
    fn command(&self, executable: &Path) -> Command {
        let mut command = Command::new(executable);
        command.args(&self.args);
        command
    }
}

/// One running `dreamvm daemon` child, SIGTERM'd (then killed) on drop.
pub struct DaemonGuard {
    /// The node name this daemon registered.
    pub node: String,
    /// The dist port it was told to bind.
    pub dist_port: u16,
    /// The Phoenix HTTPS port when the acceptance application is running.
    /// `None` for a distribution-only cluster.
    pub endpoint_port: Option<u16>,
    child: Option<Child>,
    launch: Option<DaemonLaunch>,
}

impl DaemonGuard {
    /// The pid of the running daemon, if still spawned.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Whether the daemon child has already exited.
    ///
    /// Polls `Child::try_wait` without blocking. Returns `true` when the
    /// process has exited (status reaped) and `false` while it's still
    /// running. `None` when the guard already SIGKILL'd or never spawned.
    ///
    /// Used by perf / liveness probes that need to fail fast on a daemon
    /// that died before reaching the asserted-on state (binding the
    /// endpoint port, joining the cluster, etc.) rather than waiting out
    /// the test's outer deadline.
    pub fn has_exited(&mut self) -> Option<bool> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(_)) => Some(true),
            Ok(None) => Some(false),
            Err(_) => Some(true), // pid is dead enough; can't observe further.
        }
    }

    /// Orderly SIGTERM this daemon and wait for it to exit (up to ~5s), so its
    /// teardown-time diagnostics (e.g. the scheduler wind-down migration-count
    /// line) are flushed to the captured log before the caller reads it. Falls
    /// back to SIGKILL if it lingers. Idempotent: a second call is a no-op.
    #[cfg(unix)]
    pub fn terminate_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = Command::new("kill")
                .arg("-TERM")
                .arg(child.id().to_string())
                .status();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                }
            }
        }
    }

    /// `kill -9` this daemon (the crash-handling trigger: an abrupt SIGKILL, no
    /// orderly shutdown, so the surviving peers observe a dropped connection ->
    /// `{nodedown, Node}`). Idempotent: a second call is a no-op.
    pub fn kill9(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill(); // SIGKILL on unix.
            let _ = child.wait();
        }
        self.child = None;
    }

    /// Start this stopped node from another assembled DREAM executable.
    ///
    /// The original public daemon arguments are reused, including the node
    /// name, distribution and endpoint ports, TLS material, and boot config.
    /// This models a process-level native rollout: Rust code is part of the
    /// executable image, so replacing a node means starting the updated image
    /// rather than dynamically loading a library into the old process.
    pub fn restart_with(&mut self, executable: &Path) -> Result<(), String> {
        if self.child.is_some() {
            return Err(format!("node {} is still running", self.node));
        }
        let launch = self
            .launch
            .as_ref()
            .ok_or_else(|| format!("node {} has no restartable launch", self.node))?;

        let check = launch
            .command(executable)
            .arg("--check")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| format!("could not check {}: {error}", executable.display()))?;
        if !check.success() {
            return Err(format!(
                "{} rejected the saved launch for {} with {check}",
                executable.display(),
                self.node
            ));
        }

        let child = launch
            .command(executable)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("could not restart {}: {error}", self.node))?;
        self.child = Some(child);
        Ok(())
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Prefer an orderly SIGTERM (the daemon unregisters from EPMD +
            // closes peers on SIGTERM); fall back to SIGKILL if it lingers.
            #[cfg(unix)]
            {
                // SAFETY-free: route through the `kill` CLI to avoid a libc dep
                // and keep `#![forbid(unsafe_code)]`. Best-effort.
                let _ = Command::new("kill")
                    .arg("-TERM")
                    .arg(child.id().to_string())
                    .status();
                // Give it a moment to unwind, then reap (kill if needed).
                let deadline = Instant::now() + Duration::from_millis(800);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        _ => break,
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// The cluster
// ---------------------------------------------------------------------------

/// A live 3-node DREAM acceptance cluster: a private epmd + three daemons +
/// the run's PKI + the temp dir holding the generated `dream.toml`s.
///
/// Field/drop order matters: daemons drop (SIGTERM) before the epmd guard
/// (`-kill`), and the temp dir + PKI outlive both so the `dream.toml` and PEM
/// files exist for the daemons' whole life.
pub struct Cluster {
    /// The three running daemons, in n1/n2/n3 order.
    pub daemons: Vec<DaemonGuard>,
    /// The generated PKI (CA + per-node dist certs + HTTPS cert).
    pub pki: ClusterPki,
    /// The private EPMD port used by the cluster.
    pub epmd_port: u16,
    _epmd: EpmdGuard,
    _dir: TempDir,
}

impl Cluster {
    /// The node name of daemon `idx`.
    pub fn node(&self, idx: usize) -> &str {
        &self.daemons[idx].node
    }

    /// The client-facing HTTPS certificate and key paths.
    pub fn https_cert(&self) -> (&Path, &Path) {
        (&self.pki.https.cert_pem, &self.pki.https.key_pem)
    }
}

/// A throwaway directory removed on drop (holds the per-node `dream.toml`s).
pub struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-accept-cfg-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create cluster temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Spawn the full 3-node cluster: generate the PKI, start epmd, write per-node
/// `dream.toml`s, and launch three TLS-dist daemons health-gated on `--check`.
///
/// Returns `None` (the caller self-skips) when `epmd`, the `dreamvm`
/// release binary, or `--check` health-gating is unavailable.
///
/// This distribution-only shape does not start the Phoenix application. Use
/// [`start_cluster_with_acceptance_app`] when the scenario needs the endpoint.
pub fn start_cluster() -> Option<Cluster> {
    start_cluster_inner(None)
}

/// Spawn one daemon with the Phoenix acceptance application but no node name,
/// distribution listener, or seed nodes. This isolates endpoint behavior from
/// cluster behavior.
///
/// Returns the daemon (with its `endpoint_port` populated), the
/// generated HTTPS cert/key paths the harness uses to dial the
/// endpoint, and the temp dir that owns them.
pub struct SingleDaemon {
    /// The running daemon. Killed when this struct drops.
    pub daemon: DaemonGuard,
    /// The per-run CA and leaf certificates the daemon was started with.
    pub pki: ClusterPki,
    _dir: TempDir,
    _epmd: Option<EpmdGuard>,
}

impl SingleDaemon {
    /// The client-facing HTTPS cert/key paths (shared with the cluster
    /// PKI so the same `tls_client::https_get` works).
    pub fn https_cert(&self) -> (&Path, &Path) {
        (&self.pki.https.cert_pem, &self.pki.https.key_pem)
    }
}

fn require_endpoint(single: SingleDaemon) -> Option<SingleDaemon> {
    let port = single
        .daemon
        .endpoint_port
        .expect("serving daemon has an endpoint port");
    if tcp_connectable(port, Duration::from_secs(60)) {
        return Some(single);
    }
    unavailable(format!(
        "DREAM daemon never bound its reserved HTTPS endpoint port {port}"
    ));
    None
}

/// Spawn a single dist-less daemon serving the Phoenix acceptance app.
///
/// Returns `None` when the prerequisite ebins are not built
/// (`just acceptance-fixtures` provisions them) or the release binary
/// is not present.
pub fn start_single_daemon_with_acceptance_app() -> Option<SingleDaemon> {
    let ebins = match acceptance_ebins() {
        Some(e) => e,
        None => {
            unavailable(
                "acceptance ebins are not built; run `just acceptance-fixtures` to provision OTP, Elixir, and dream_acceptance",
            );
            return None;
        }
    };
    let bin = match dream_cli_bin() {
        Some(b) => b,
        None => {
            unavailable(
                "the dreamvm release binary was not found; run `cargo build --release -p dreamvm-cli`",
            );
            return None;
        }
    };
    // The single-daemon variant gets its own private EPMD so we don't
    // contend with any other test's port. We give the daemon a node
    // name + cookie so its run_until_signal scheduler drive loop kicks
    // in (without a node name, daemon_cmd's run_node skips the loop
    // and just parks on wait_for_shutdown, which means no one drives
    // the bandit acceptors).
    let epmd = require(EpmdGuard::start(), "could not start a private EPMD")?;
    let epmd_addr = epmd.address();
    let pki = ClusterPki::generate("single", 1);
    let dir = TempDir::new("single");

    // dist-less + no [boot] script + [code] paths + start_apps. The
    // daemon does still EPMD-register but never seeds peers; the single
    // daemon's scheduler drive loop is what we want, not the cluster
    // formation.
    let toml = write_single_node_toml(
        dir.path(),
        &ebins,
        &["dream_acceptance"],
        &pki.node_dist[0].cert_pem,
        &pki.node_dist[0].key_pem,
        &pki.ca_pem,
        &epmd_addr,
    );
    let https_port = free_port();
    let sys_config = write_sys_config(
        dir.path(),
        0,
        https_port,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    );

    // Health-gate the binary first (--check). Pass the SAME --sys-config the
    // launch below uses: --check parses the sys.config it would boot with, so
    // the gate validates the real launch shape (server: true, HTTPS-only,
    // cert/key paths, acceptor overrides), not a sys-config-less subset.
    let check = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .arg("--check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match check {
        Ok(status) if status.success() => {}
        other => {
            unavailable(format!(
                "`dreamvm daemon --check` did not succeed: {other:?}"
            ));
            return None;
        }
    }

    let child = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn();
    let child = require(child.ok(), "could not start the single DREAM daemon")?;

    require_endpoint(SingleDaemon {
        daemon: DaemonGuard {
            node: SINGLE_NODE_NAME.to_string(),
            dist_port: 0,
            endpoint_port: Some(https_port),
            child: Some(child),
            launch: None,
        },
        pki,
        _dir: dir,
        _epmd: Some(epmd),
    })
}

/// Node name used by the single-daemon variant. Hostname matches the
/// cluster naming so the same TLS leaf certs (with `127.0.0.1` SAN +
/// `localhost` DNS) are reusable.
pub const SINGLE_NODE_NAME: &str = "single@127.0.0.1";

/// Diagnostic label for the dist-less single-daemon variant. Not a real
/// node name -- the daemon is configured without one so no dist surface
/// runs.
pub const NO_DIST_LABEL: &str = "no-dist";

/// Select where Tokenboard's BEAM application code comes from.
///
/// Release acceptance sets `DREAM_ACCEPTANCE_APP_SOURCE=bundle`. A direct
/// Cargo run defaults to the filesystem fixture so contributors can still run
/// a source-backed test after `just acceptance-fixtures`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TokenboardAppSource {
    Bundle,
    Filesystem,
}

fn tokenboard_app_source() -> Option<(TokenboardAppSource, Vec<PathBuf>)> {
    match std::env::var("DREAM_ACCEPTANCE_APP_SOURCE").as_deref() {
        Ok("bundle") => Some((TokenboardAppSource::Bundle, Vec::new())),
        Ok("filesystem") | Err(std::env::VarError::NotPresent) => {
            let Some(ebins) = acceptance_ebins() else {
                unavailable(
                    "acceptance ebins are not built; run `just acceptance-fixtures` or select the assembled Tokenboard binary with DREAM_ACCEPTANCE_APP_SOURCE=bundle",
                );
                return None;
            };
            Some((TokenboardAppSource::Filesystem, ebins))
        }
        Ok(value) => {
            panic!("DREAM_ACCEPTANCE_APP_SOURCE must be `bundle` or `filesystem`, got {value:?}")
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("DREAM_ACCEPTANCE_APP_SOURCE is not valid UTF-8")
        }
    }
}

fn tokenboard_executable(
    source: TokenboardAppSource,
    executable: PathBuf,
    runtime_dir: &Path,
) -> PathBuf {
    if source == TokenboardAppSource::Filesystem {
        return executable;
    }

    let name = executable
        .file_name()
        .expect("Tokenboard executable path has a file name");
    let isolated = runtime_dir.join(name);
    std::fs::copy(&executable, &isolated).unwrap_or_else(|error| {
        panic!(
            "copy assembled Tokenboard executable {} to source-isolated runtime {}: {error}",
            executable.display(),
            isolated.display()
        )
    });
    isolated
}

/// Spawn a single dist-less daemon serving Tokenboard.
///
/// In release acceptance, the daemon runs a copied assembled executable from
/// the generated runtime directory and receives no filesystem code paths. The
/// explicit development recipe instead supplies the production Mix ebins.
///
/// Compare this with the distribution-enabled single-daemon variant to
/// distinguish endpoint failures from interference by distribution processes.
pub fn start_tokenboard_daemon() -> Option<SingleDaemon> {
    let (app_source, ebins) = tokenboard_app_source()?;
    let source_bin = match dream_cli_bin() {
        Some(b) => b,
        None => {
            unavailable("the Tokenboard executable was not found; run `just acceptance-test TEST`");
            return None;
        }
    };

    start_no_dist_acceptance_daemon(app_source, source_bin, ebins)
}

/// Spawn a source-backed dist-less daemon serving the Phoenix fixture.
///
/// VM-focused acceptance tests use this path for their short edit loop. The
/// Tokenboard release scenarios use [`start_tokenboard_daemon`] instead.
pub fn start_single_daemon_no_dist_with_acceptance_app() -> Option<SingleDaemon> {
    let ebins = match acceptance_ebins() {
        Some(ebins) => ebins,
        None => {
            unavailable(
                "acceptance ebins are not built; run `just acceptance-fixtures` to provision OTP, Elixir, and dream_acceptance",
            );
            return None;
        }
    };
    let bin = match dream_cli_bin() {
        Some(bin) => bin,
        None => {
            unavailable(
                "the dreamvm release binary was not found; run `cargo build --release -p dreamvm-cli`",
            );
            return None;
        }
    };

    start_no_dist_acceptance_daemon(TokenboardAppSource::Filesystem, bin, ebins)
}

fn start_no_dist_acceptance_daemon(
    app_source: TokenboardAppSource,
    source_bin: PathBuf,
    ebins: Vec<PathBuf>,
) -> Option<SingleDaemon> {
    let pki = ClusterPki::generate(NO_DIST_LABEL, 1);
    let dir = TempDir::new(NO_DIST_LABEL);
    let bin = tokenboard_executable(app_source, source_bin, dir.path());

    let toml = write_no_dist_node_toml(dir.path(), &ebins, &["dream_acceptance"]);
    let https_port = free_port();
    let sys_config = write_sys_config(
        dir.path(),
        0,
        https_port,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    );

    // Same --check-validates-the-launch-shape contract as the dist-enabled
    // single-daemon path: pass the launch --sys-config to the health gate.
    let check = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .arg("--check")
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match check {
        Ok(status) if status.success() => {}
        other => {
            unavailable(format!(
                "`dreamvm daemon --check` did not succeed: {other:?}"
            ));
            return None;
        }
    }

    let child = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn();
    let child = require(child.ok(), "could not start the dist-less DREAM daemon")?;

    require_endpoint(SingleDaemon {
        daemon: DaemonGuard {
            node: NO_DIST_LABEL.to_string(),
            dist_port: 0,
            endpoint_port: Some(https_port),
            child: Some(child),
            launch: None,
        },
        pki,
        _dir: dir,
        _epmd: None,
    })
}

/// A single dist-less serving daemon booted at an explicit `+S N` scheduler
/// count with `DREAM_SERVING_STEAL=on` (steal-on-idle serving), its stdout+stderr
/// captured to a log file the caller can grep.
///
/// This shape runs a multi-scheduler (`+S N`) serving daemon whose shutdown
/// migration-count line
/// (`daemon_cmd.rs`, emitted at teardown when `N > 1` under `DREAM_SERVING_STEAL=on`)
/// is readable, so a test can assert that work migrated off the boot scheduler
/// and scan for the misrouted-reply signature. It matches
/// [`start_single_daemon_no_dist_with_acceptance_app`] except it (a) forces the
/// scheduler count via `DREAM_SCHEDULERS`, (b) opts serving into steal-on-idle via
/// `DREAM_SERVING_STEAL=on`, and (c) captures the daemon's log into
/// `<tempdir>/daemon.log` via `DREAM_LOG_FILE` (the `tracing` file sink, opened in
/// Rust). An fd-1 `> log 2>&1` redirect came back EMPTY on this serve-loop path
/// because the endpoint boot reopens fd 1; `DREAM_LOG_FILE` bypasses fd 1 entirely.
pub struct CapturedDaemon {
    /// The daemon and its PKI, owning the temp dir `log_path` lives in.
    pub single: SingleDaemon,
    /// Path to the daemon's captured stdout+stderr (lives in the guard's temp
    /// dir, so it survives as long as the returned `SingleDaemon`).
    pub log_path: PathBuf,
}

/// Boot a dist-less steal-ON serving daemon at `+S schedulers` with captured
/// output.
///
/// Returns `None` (a clean SKIP) when the acceptance ebins or the release
/// binary are missing -- same contract as the other starters.
pub fn start_captured_serving_daemon_at(schedulers: usize) -> Option<CapturedDaemon> {
    let ebins = match acceptance_ebins() {
        Some(e) => e,
        None => {
            unavailable(
                "acceptance ebins are not built; run `just acceptance-fixtures` to provision OTP, Elixir, and dream_acceptance",
            );
            return None;
        }
    };
    let bin = match dream_cli_bin() {
        Some(b) => b,
        None => {
            unavailable(
                "the dreamvm release binary was not found; run `cargo build --release -p dreamvm-cli`",
            );
            return None;
        }
    };

    let pki = ClusterPki::generate(NO_DIST_LABEL, 1);
    let dir = TempDir::new(NO_DIST_LABEL);

    let toml = write_no_dist_node_toml(dir.path(), &ebins, &["dream_acceptance"]);
    let https_port = free_port();
    let sys_config = write_sys_config(
        dir.path(),
        0,
        https_port,
        &pki.https.cert_pem,
        &pki.https.key_pem,
    );

    // `DREAM_SCHEDULERS` sets the daemon's BEAM-scheduler thread count (release
    // builds honour it directly; see `resolve_scheduler_count`). The saturation
    // gate needs N>1 so the serve loop builds a real sibling set and steal-on-idle
    // can migrate connection handlers off the boot scheduler.
    let sched = schedulers.max(1).to_string();

    let check = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .arg("--check")
        .env("DREAM_SCHEDULERS", &sched)
        .env("DREAM_SERVING_STEAL", "on")
        // The gate's correctness signals -- the scheduler wind-down migration
        // count (a `daemon_note!` = `tracing::info!`) AND the migration diagnostics
        // -- are emitted at `info`. Without `DREAM_LOG=info` the wind-down line
        // never lands in the captured log, so `parse_migration_count` finds nothing
        // and the gate cannot prove migration happened (gate (c) goes vacuous). Set
        // it for BOTH the `--check` probe and the real launch below.
        .env("DREAM_LOG", "info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match check {
        Ok(status) if status.success() => {}
        other => {
            unavailable(format!(
                "`dreamvm daemon --check` did not succeed: {other:?}"
            ));
            return None;
        }
    }

    // Capture via `DREAM_LOG_FILE`, NOT an fd-1 `> log 2>&1` redirect. On the
    // serve-loop / `--sys-config` / endpoint boot path the daemon's fd 1 is
    // reopened (embedded-OTP io-tree / discard sink), so a stdout redirect comes
    // back EMPTY -- the documented "KNOWN GATE-USABILITY DEFECT". `DREAM_LOG_FILE`
    // routes the `tracing` fmt layer to a file opened directly in Rust (bypassing
    // fd 1 entirely), so it reliably captures BOTH the wind-down migration line
    // (now a `tracing::info!`, daemon_cmd.rs) AND the bridged OTP/Elixir Logger
    // events (the misroute `handle_info` warning + the `removed_failing_handler`
    // cascade route through `backend::emit -> bridge_to_tracing`). A direct spawn
    // makes the recorded child PID the VM -- SIGTERM reaps the node.
    let log_path = dir.path().join("daemon.log");
    let child = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .env("DREAM_SCHEDULERS", &sched)
        .env("DREAM_SERVING_STEAL", "on")
        // `info` so the wind-down migration line + the Logger misroute events are
        // emitted; `DREAM_LOG_FILE` so they land in a readable file the gate parses.
        .env("DREAM_LOG", "info")
        .env("DREAM_LOG_FILE", &log_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let child = require(child.ok(), "could not start the captured DREAM daemon")?;

    let single = require_endpoint(SingleDaemon {
        daemon: DaemonGuard {
            node: NO_DIST_LABEL.to_string(),
            dist_port: 0,
            endpoint_port: Some(https_port),
            child: Some(child),
            launch: None,
        },
        pki,
        _dir: dir,
        _epmd: None,
    })?;
    Some(CapturedDaemon { single, log_path })
}

/// Write a dist-less single-node `dream.toml`: no `node = "..."` line,
/// no `[dist]` section, no `[cluster]` section. Just the code path,
/// the boot start_apps list, and the bare minimum the daemon needs to
/// come up dist-less.
fn write_no_dist_node_toml(dir: &Path, code_paths: &[PathBuf], start_apps: &[&str]) -> PathBuf {
    let path = dir.join("dream-no-dist.toml");
    let mut toml = String::new();
    if !code_paths.is_empty() {
        toml.push_str("[code]\npaths = [");
        for (i, p) in code_paths.iter().enumerate() {
            if i > 0 {
                toml.push_str(", ");
            }
            toml.push_str(&format!("\"{}\"", p.display()));
        }
        toml.push_str("]\n");
    }
    if !start_apps.is_empty() {
        toml.push_str("\n[boot]\nstart_apps = [");
        for (i, a) in start_apps.iter().enumerate() {
            if i > 0 {
                toml.push_str(", ");
            }
            toml.push_str(&format!("\"{a}\""));
        }
        toml.push_str("]\n");
    }
    let mut f = std::fs::File::create(&path).expect("create dream-no-dist.toml");
    f.write_all(toml.as_bytes())
        .expect("write dream-no-dist.toml");
    path
}

/// Write a single-node `dream.toml`: TLS dist material for the node,
/// but no seed nodes (the daemon is alone). This is the bisection
/// shape -- the daemon has its scheduler drive loop running
/// (run_until_signal goes when a node name is configured) but no
/// cross-node activity.
#[allow(clippy::too_many_arguments)]
fn write_single_node_toml(
    dir: &Path,
    code_paths: &[PathBuf],
    start_apps: &[&str],
    cert: &Path,
    key: &Path,
    ca: &Path,
    epmd_addr: &str,
) -> PathBuf {
    let path = dir.join("dream-single.toml");
    let dist_port = free_port();
    let mut toml = format!(
        "node = \"{SINGLE_NODE_NAME}\"\n\
         cookie = \"{COOKIE}\"\n\
         \n\
         [dist]\n\
         port_min = {dist_port}\n\
         port_max = {dist_port}\n\
         epmd = \"{epmd_addr}\"\n\
         tls_cert = \"{cert}\"\n\
         tls_key = \"{key}\"\n\
         tls_ca = \"{ca}\"\n\
         tls_verify = \"mutual\"\n\
         \n\
         [cluster]\n\
         seed_nodes = []\n",
        cert = cert.display(),
        key = key.display(),
        ca = ca.display(),
    );
    if !code_paths.is_empty() {
        toml.push_str("\n[code]\npaths = [");
        for (i, p) in code_paths.iter().enumerate() {
            if i > 0 {
                toml.push_str(", ");
            }
            toml.push_str(&format!("\"{}\"", p.display()));
        }
        toml.push_str("]\n");
    }
    if !start_apps.is_empty() {
        toml.push_str("\n[boot]\nstart_apps = [");
        for (i, a) in start_apps.iter().enumerate() {
            if i > 0 {
                toml.push_str(", ");
            }
            toml.push_str(&format!("\"{a}\""));
        }
        toml.push_str("]\n");
    }
    let mut f = std::fs::File::create(&path).expect("create dream-single.toml");
    f.write_all(toml.as_bytes())
        .expect("write dream-single.toml");
    path
}

/// Spawn a three-node cluster with the Phoenix acceptance app on each node.
/// Each daemon's `dream.toml` carries the OTP, Elixir,
/// / `dream_acceptance` ebin paths so cross-module calls auto-load the
/// supervision tree, and a per-node `sys.config` overrides the endpoint
/// environment to enable an HTTPS listener on a per-node port.
///
/// Returns `None` when the prerequisite ebins are not built
/// (`just acceptance-fixtures` provisions them) or any other start_cluster
/// dependency is unavailable.
pub fn start_cluster_with_acceptance_app() -> Option<Cluster> {
    let ebins = match acceptance_ebins() {
        Some(e) => e,
        None => {
            unavailable(
                "acceptance ebins are not built; run `just acceptance-fixtures` to provision OTP, Elixir, and dream_acceptance",
            );
            return None;
        }
    };
    start_cluster_inner(Some(ebins))
}

/// Spawn three Tokenboard nodes from the assembled executable selected by the
/// release acceptance recipe.
///
/// No filesystem code paths are supplied: the Phoenix application and native
/// Rust component must both come from the copied release artifact.
pub fn start_tokenboard_cluster() -> Option<Cluster> {
    let (source, code_paths) = tokenboard_app_source()?;
    if source != TokenboardAppSource::Bundle {
        unavailable(
            "the Tokenboard rollout requires assembled application artifacts; set DREAM_ACCEPTANCE_APP_SOURCE=bundle",
        );
        return None;
    }
    let executable = match dream_cli_bin() {
        Some(executable) => executable,
        None => {
            unavailable("the assembled Tokenboard executable was not found");
            return None;
        }
    };
    start_cluster_with_binary(Some(code_paths), executable)
}

/// Locate the updated Tokenboard artifact used for a rolling replacement.
pub fn updated_tokenboard_bin() -> Option<PathBuf> {
    let path = match std::env::var_os("DREAM_ACCEPTANCE_UPDATED_BIN") {
        Some(path) => PathBuf::from(path),
        None => {
            unavailable(
                "DREAM_ACCEPTANCE_UPDATED_BIN does not name the assembled Tokenboard update",
            );
            return None;
        }
    };
    if !path.is_file() {
        unavailable(format!(
            "the updated Tokenboard executable does not exist at {}",
            path.display()
        ));
        return None;
    }
    Some(path)
}

fn start_cluster_inner(code_paths: Option<Vec<PathBuf>>) -> Option<Cluster> {
    let bin = match dream_cli_bin() {
        Some(b) => b,
        None => {
            unavailable(
                "the dreamvm release binary was not found; run `cargo build --release -p dreamvm-cli`",
            );
            return None;
        }
    };
    start_cluster_with_binary(code_paths, bin)
}

fn start_cluster_with_binary(code_paths: Option<Vec<PathBuf>>, bin: PathBuf) -> Option<Cluster> {
    if !epmd_available() {
        return None;
    }

    let epmd = require(EpmdGuard::start(), "could not start a private EPMD")?;
    let epmd_addr = epmd.address();
    let epmd_port = epmd.port;
    let pki = ClusterPki::generate("cluster", NODE_NAMES.len());
    let dir = TempDir::new("cluster");

    // Every node seeds every other node: the three daemons dial each other on
    // boot (and reconnect on drop) to form the TLS dist mesh (C9).
    let seeds: Vec<String> = NODE_NAMES.iter().map(|n| n.to_string()).collect();
    let start_apps: &[&str] = if code_paths.is_some() {
        &["dream_acceptance"]
    } else {
        &[]
    };
    let code_paths_slice: &[PathBuf] = code_paths.as_deref().unwrap_or(&[]);

    // Validate n1's launch configuration before spawning long-lived daemons.
    let probe_toml = write_dream_toml(
        dir.path(),
        0,
        NODE_NAMES[0],
        free_port(),
        &pki.node_dist[0].cert_pem,
        &pki.node_dist[0].key_pem,
        &pki.ca_pem,
        &epmd_addr,
        &seeds,
        code_paths_slice,
        start_apps,
    );
    // When running the acceptance-app shape, the daemons launch with a per-node
    // `--sys-config` that materially changes the runtime (server: true,
    // HTTPS-only, cert/key paths, acceptor overrides). The health gate must
    // validate that real launch shape, so pass a representative node-0
    // sys.config to `--check` -- otherwise the gate would green-light a config
    // the daemons cannot actually boot with. (Per-node port differences are
    // immaterial to `--check`, which only parses the file's shape.)
    let mut check = Command::new(&bin);
    check.arg("daemon").arg("--config").arg(&probe_toml);
    if code_paths.is_some() {
        let probe_sys_config = write_sys_config(
            dir.path(),
            0,
            free_port(),
            &pki.https.cert_pem,
            &pki.https.key_pem,
        );
        check.arg("--sys-config").arg(&probe_sys_config);
    }
    let check = check
        .arg("--check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match check {
        Ok(status) if status.success() => {}
        other => {
            unavailable(format!(
                "`dreamvm daemon --check` did not succeed: {other:?}"
            ));
            return None;
        }
    }

    // Reserve every listener before launching any daemon. Otherwise an
    // ephemeral bind-and-drop can return the same port for two daemons that
    // have not reached their bind yet. Future nodes retain their reservations
    // while each launched node takes ownership of its port.
    let port_reservations = NODE_NAMES
        .iter()
        .map(|_| {
            let dist = TcpPortReservation::reserve().expect("reserve a DREAM distribution port");
            let endpoint = code_paths
                .is_some()
                .then(|| TcpPortReservation::reserve().expect("reserve a DREAM endpoint port"));
            (dist, endpoint)
        })
        .collect::<Vec<_>>();

    // Spawn the three long-lived daemons, each pointed at the private EPMD and
    // seeded with the other two nodes.
    let mut daemons = Vec::with_capacity(NODE_NAMES.len());
    for (idx, (node, (dist_reservation, endpoint_reservation))) in
        NODE_NAMES.iter().zip(port_reservations).enumerate()
    {
        let dist_port = dist_reservation.port();
        let toml = write_dream_toml(
            dir.path(),
            idx,
            node,
            dist_port,
            &pki.node_dist[idx].cert_pem,
            &pki.node_dist[idx].key_pem,
            &pki.ca_pem,
            &epmd_addr,
            &seeds,
            code_paths_slice,
            start_apps,
        );
        let mut launch_args = vec![
            OsString::from("daemon"),
            OsString::from("--config"),
            toml.as_os_str().to_owned(),
        ];

        // Per-node sys.config carries the endpoint environment override
        // (server: true, HTTPS-only on a per-node port). It is written only for
        // the acceptance-app shape; the dist-only cluster has no endpoint.
        // The HTTPS leaf cert + key come from the shared cluster PKI.
        let endpoint_port = if let Some(reservation) = endpoint_reservation.as_ref() {
            let port = reservation.port();
            let sys_config = write_sys_config(
                dir.path(),
                idx,
                port,
                &pki.https.cert_pem,
                &pki.https.key_pem,
            );
            launch_args.push(OsString::from("--sys-config"));
            launch_args.push(sys_config.as_os_str().to_owned());
            Some(port)
        } else {
            None
        };

        let launch = DaemonLaunch { args: launch_args };
        dist_reservation.release();
        if let Some(reservation) = endpoint_reservation {
            reservation.release();
        }
        let child = launch
            .command(&bin)
            .stdin(Stdio::null())
            // Inherit stdout/stderr so a failing daemon's banner/error is
            // visible in the test output (it is dev tooling; loud is good).
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn();
        let child = require(child.ok(), format!("could not start DREAM daemon {node}"))?;
        let daemon = DaemonGuard {
            node: node.to_string(),
            dist_port,
            endpoint_port,
            child: Some(child),
            launch: Some(launch),
        };
        if !tcp_connectable(dist_port, Duration::from_secs(60)) {
            unavailable(format!(
                "DREAM daemon {node} never bound its reserved distribution port {dist_port}"
            ));
            return None;
        }
        daemons.push(daemon);
    }

    Some(Cluster {
        daemons,
        pki,
        epmd_port,
        _epmd: epmd,
        _dir: dir,
    })
}

/// Discover the OTP / Elixir / `dream_acceptance` ebin directories that
/// the daemon needs on its code path to lazy-load the Phoenix supervision
/// tree. Returns `None` if any of the three roots is absent (the daemon
/// would crash on first cross-module call into an unloaded module).
///
fn acceptance_ebins() -> Option<Vec<PathBuf>> {
    let otp = require_otp("acceptance application code path")?;
    let elixir_root = discover_elixir_root()?;
    let phoenix_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../acceptance/phoenix_app/_build/prod/lib")
        .canonicalize()
        .ok()?;
    if !phoenix_root.is_dir() {
        return None;
    }

    let mut out = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));
    out.extend(collect_app_ebins(&elixir_root.join("lib")));
    out.extend(collect_app_ebins(&phoenix_root));
    Some(out)
}

/// Resolve an Elixir installation from `DREAM_ELIXIR_ROOT` or `elixir` on
/// `PATH`. An explicitly selected but incomplete root is a configuration error.
fn discover_elixir_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("DREAM_ELIXIR_ROOT").map(PathBuf::from) {
        assert!(
            root.join("lib/elixir/ebin").is_dir(),
            "DREAM_ELIXIR_ROOT={} has no lib/elixir/ebin directory",
            root.display()
        );
        return Some(root);
    }

    let output = Command::new("elixir")
        .args(["-e", "IO.write(:code.lib_dir(:elixir))"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let app_dir = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    let root = app_dir.parent()?.parent()?.to_path_buf();
    root.join("lib/elixir/ebin").is_dir().then_some(root)
}

/// Walk one `lib/<app>/ebin` shape (OTP / Elixir install layout) and
/// collect every `ebin/` directory found.
fn collect_app_ebins(lib_root: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(lib_root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}
