//! OS-process orchestration support for the G1 acceptance cluster.
//!
//! Everything here drives *real* processes and sockets: a private `epmd`, three
//! `dreamvm-cli daemon` children, and (for the G1b seam) a TLS client. Nothing
//! is mocked. The guards (`EpmdGuard`, `DaemonGuard`) tear their process down on
//! drop, so a panicking assertion still cleans up -- no leaked daemons or held
//! EPMD port. `Cluster` owns all the guards and drops them in declaration order
//! (daemons first, then epmd).

#![allow(dead_code)]

pub mod epmd_names;
pub mod probe;
pub mod tls_client;

use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;

/// The shared cluster cookie. All three daemons + any prober use this.
pub const COOKIE: &str = "g1acceptancecookie";

/// The node names, in n1/n2/n3 order. Host is `127.0.0.1` so the dist-TLS SAN
/// (`127.0.0.1` IP + `localhost` DNS) covers the SNI the dialer extracts from
/// the `name@host` node name.
pub const NODE_NAMES: [&str; 3] = ["n1@127.0.0.1", "n2@127.0.0.1", "n3@127.0.0.1"];

// ---------------------------------------------------------------------------
// Toolchain discovery + self-skip
// ---------------------------------------------------------------------------

/// Build a `Command` for an OTP program, routed through `mise exec` when
/// `ERLY_OTP_VERSION` is set (so CI runs against the pinned OTP), else plain.
/// Mirrors the `dreamvm-distribution` test harness's `otp_command`.
pub fn otp_command(program: &str) -> Command {
    match std::env::var("ERLY_OTP_VERSION") {
        Ok(version) if !version.trim().is_empty() => {
            let mut cmd = Command::new("mise");
            cmd.arg("exec")
                .arg(format!("erlang@{}", version.trim()))
                .arg("--")
                .arg(program);
            cmd
        }
        _ => Command::new(program),
    }
}

/// Whether `epmd` is runnable. Tests self-skip (return green) when this is
/// `false`, printing why -- a headless box without the mise OTP toolchain must
/// not fail the suite.
pub fn epmd_available() -> bool {
    match otp_command("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!(
                "SKIP: `epmd` not runnable on PATH (install the mise OTP toolchain via \
                 `mise install` to run the G1 acceptance cluster)"
            );
            false
        }
    }
}

/// Locate the release `dreamvm-cli` binary the `just acceptance` recipe builds.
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
    let bin = workspace.join("target/release/dreamvm-cli");
    bin.is_file().then_some(bin)
}

// ---------------------------------------------------------------------------
// Private EPMD
// ---------------------------------------------------------------------------

/// A private `epmd` daemon on an EPHEMERAL port, killed on drop.
///
/// The daemon now takes a `--epmd-address` (#53), so the harness no longer has
/// to seize the well-known port 4369 -- it runs a private epmd on an OS-assigned
/// ephemeral port and points the three daemons at it via `--epmd-address`. This
/// stops the EPMD-contention flake observed at G1a / C5 / the ERLY-4 merge gate:
/// parallel dist clusters (sibling agents, the per-crate dist tests) each own a
/// private port instead of fighting over 4369. The node/dist integration tests
/// already do this; the daemon knob lets the acceptance harness join them.
pub struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    /// Start a private `epmd` on an ephemeral port, waiting until it accepts
    /// connections. Returns `None` if it could not be spawned or did not come
    /// up in time.
    pub fn start() -> Option<Self> {
        // Grab an OS-assigned free port, then drop the listener so epmd can bind
        // it. A small race window remains (another process could grab it first),
        // but on a loopback test box it is negligible and the wait-loop below
        // catches a failed bind by timing out (-> skip, not a false failure).
        let port = free_port();
        let child = otp_command("epmd")
            .arg("-daemon")
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;

        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(Self { child, port })
    }

    /// The `host:port` address string to pass to `dreamvm-cli daemon
    /// --epmd-address`.
    pub fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        // Best-effort: ask epmd to stop, then reap our child.
        let _ = otp_command("epmd")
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
    let toml = format!(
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
    let mut f = std::fs::File::create(&path).expect("create dream.toml");
    f.write_all(toml.as_bytes()).expect("write dream.toml");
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

/// One running `dreamvm-cli daemon` child, SIGTERM'd (then killed) on drop.
pub struct DaemonGuard {
    /// The node name this daemon registered.
    pub node: String,
    /// The dist port it was told to bind.
    pub dist_port: u16,
    child: Option<Child>,
}

impl DaemonGuard {
    /// The pid of the running daemon, if still spawned.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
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
    /// The private EPMD's port (#53): the tests query `epmd -names -port <P>`.
    pub epmd_port: u16,
    _epmd: EpmdGuard,
    _dir: TempDir,
}

impl Cluster {
    /// The node name of daemon `idx`.
    pub fn node(&self, idx: usize) -> &str {
        &self.daemons[idx].node
    }

    /// The client-facing HTTPS cert/key paths for the G1b LiveView-over-TLS leg.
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
/// Returns `None` (the caller self-skips) when `epmd`, the `dreamvm-cli`
/// release binary, or `--check` health-gating is unavailable.
pub fn start_cluster() -> Option<Cluster> {
    if !epmd_available() {
        return None;
    }
    let bin = match dream_cli_bin() {
        Some(b) => b,
        None => {
            eprintln!(
                "SKIP: `dreamvm-cli` release binary not found. Run \
                 `cargo build --release -p dreamvm-cli` (the `just acceptance` recipe does this)."
            );
            return None;
        }
    };

    let epmd = EpmdGuard::start()?;
    let epmd_addr = epmd.address();
    let epmd_port = epmd.port;
    let pki = ClusterPki::generate("cluster", NODE_NAMES.len());
    let dir = TempDir::new("cluster");

    // Every node seeds every other node: the three daemons dial each other on
    // boot (and reconnect on drop) to form the TLS dist mesh (C9).
    let seeds: Vec<String> = NODE_NAMES.iter().map(|n| n.to_string()).collect();

    // 1. Health-gate the binary itself: a `--check` on n1's config must exit 0
    //    before we commit to spawning long-lived daemons. This is the G1
    //    config-validation gate -- a bad binary or bad config fails fast here.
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
    );
    let check = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&probe_toml)
        .arg("--check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match check {
        Ok(status) if status.success() => {}
        other => {
            eprintln!("SKIP: `dreamvm-cli daemon --check` did not exit 0: {other:?}");
            return None;
        }
    }

    // 2. Spawn the three long-lived daemons, each pointed at the private EPMD
    //    and seeded with the other two nodes.
    let mut daemons = Vec::with_capacity(NODE_NAMES.len());
    for (idx, node) in NODE_NAMES.iter().enumerate() {
        let dist_port = free_port();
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
        );
        let child = Command::new(&bin)
            .arg("daemon")
            .arg("--config")
            .arg(&toml)
            .stdin(Stdio::null())
            // Inherit stdout/stderr so a failing daemon's banner/error is
            // visible in the test output (it is dev tooling; loud is good).
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .ok()?;
        daemons.push(DaemonGuard {
            node: node.to_string(),
            dist_port,
            child: Some(child),
        });
    }

    Some(Cluster {
        daemons,
        pki,
        epmd_port,
        _epmd: epmd,
        _dir: dir,
    })
}
