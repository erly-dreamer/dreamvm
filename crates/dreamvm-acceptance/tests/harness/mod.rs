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
use dreamvm_test::toolchain::SpawnedEpmd;
use dreamvm_test::toolchain::{OtpInstallation, free_port};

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
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            unavailable(format!("{context}: {error}"));
            return None;
        }
        Err(error) => panic!("{context}: OTP discovery failed: {error}"),
    };
    otp.require_canonical_beam()
        .unwrap_or_else(|error| panic!("{context}: oracle must be canonical C BEAM: {error}"));
    Some(otp)
}

/// Resolve a required executable from an already selected OTP installation.
///
/// A selected installation missing one of its expected tools is malformed and
/// must fail rather than disguising the problem as an unavailable environment.
pub fn otp_executable(otp: &OtpInstallation, program: &str) -> PathBuf {
    otp.executable(program)
        .unwrap_or_else(|error| panic!("{error}"))
}

/// Materialise the `r5_dist_app` ebin under `dir` from the committed `.beam`
/// fixtures plus a generated `.app`, the same shape the C BEAM oracle escripts
/// build. `description` lands in the `.app` resource. Returns the ebin dir.
pub fn build_dist_app_ebin(dir: &Path, description: &str) -> PathBuf {
    let ebin = dir.join("r5_dist_app").join("ebin");
    std::fs::create_dir_all(&ebin).expect("create app ebin");
    for stem in ["r5_dist_app", "r5_dist_app_sup", "r5_dist_app_server"] {
        let bytes = dreamvm_test_support::fixtures::fixture_bytes(stem);
        std::fs::write(ebin.join(format!("{stem}.beam")), bytes).expect("write app .beam");
    }
    let app_resource = format!(
        "\
{{application, r5_dist_app,
 [{{description, \"{description}\"}},
  {{vsn, \"1.0.0\"}},
  {{modules, [r5_dist_app, r5_dist_app_sup, r5_dist_app_server]}},
  {{registered, [r5_dist_app_sup, r5_dist_app_server]}},
  {{applications, [kernel, stdlib]}},
  {{mod, {{r5_dist_app, []}}}}]}}.
"
    );
    std::fs::write(ebin.join("r5_dist_app.app"), app_resource).expect("write .app");
    ebin
}

/// Generate a `sys.config` string for distributed app failover/takeover between `n1` and `n2`.
pub fn dist_app_sys_config(n1: &str, n2: &str, peer: &str, timeout_ms: u64) -> String {
    format!(
        "[\n  \
         {{kernel, [\n    \
           {{distributed, [{{r5_dist_app, ['{n1}', '{n2}']}}]}},\n    \
           {{sync_nodes_mandatory, ['{peer}']}},\n    \
           {{sync_nodes_timeout, {timeout_ms}}}\n  \
         ]}}\n\
         ].\n"
    )
}

/// Whether `epmd` can be selected for this run.
pub fn epmd_available() -> bool {
    let Some(otp) = require_otp("epmd prerequisite") else {
        return false;
    };
    let _ = otp_executable(&otp, "epmd");
    true
}

/// Locate the `dreamvm` binary under test.
///
/// `DREAMVM_BIN` names it explicitly (the `just acceptance` recipes point it
/// at the assembled release binary). Otherwise the binary is found beside the
/// test executable's Cargo profile directory: the walk up from the test binary
/// covers both `<profile>/deps/` and `<profile>/build/<crate>/<hash>/out/`, and
/// checks each ancestor and its `release`/`debug` children.
///
/// # Panics
///
/// Panics when the binary is missing. It is the product under test, not an
/// optional prerequisite, so a run without it must fail rather than report a
/// green skip.
pub fn dream_cli_bin() -> PathBuf {
    if let Some(explicit) = std::env::var_os("DREAMVM_BIN") {
        let p = PathBuf::from(explicit);
        assert!(
            p.is_file(),
            "DREAMVM_BIN names {}, which is not a file",
            p.display()
        );
        return p;
    }
    let exe = std::env::current_exe().expect("test executable path");
    let found = exe.ancestors().skip(1).find_map(|dir| {
        [dir.to_path_buf(), dir.join("release"), dir.join("debug")]
            .into_iter()
            .flat_map(|d| ["dreamvm", "dreamvm-cli"].map(|name| d.join(name)))
            .find(|candidate| candidate.is_file())
    });
    found.unwrap_or_else(|| {
        panic!(
            "no `dreamvm` binary beside {}; build it with `cargo build -p dreamvm-cli` \
             or set DREAMVM_BIN",
            exe.display()
        )
    })
}

// ---------------------------------------------------------------------------
// Private EPMD
// ---------------------------------------------------------------------------

/// A private `epmd` process on an ephemeral port, killed on drop.
///
/// The harness uses an OS-assigned port and points every daemon at it through
/// `--epmd-address`, so parallel clusters do not contend for port 4369.
///
/// A thin wrapper over the shared [`SpawnedEpmd`], which owns the spawn, the
/// readiness poll, and the teardown; only the port reservation and the
/// "OTP absent means skip" policy are this harness's own.
pub struct EpmdGuard {
    inner: SpawnedEpmd,
    port: u16,
}

impl EpmdGuard {
    /// Start a private `epmd` on an ephemeral port, waiting until it accepts
    /// connections. Returns `None` if OTP is absent or it did not come up.
    pub fn start() -> Option<Self> {
        let otp = require_otp("private EPMD")?;
        let reservation = TcpPortReservation::reserve().expect("reserve a private EPMD port");
        let port = reservation.port();
        // Hold the port until every launch argument is ready, then hand it
        // straight to EPMD; the shared guard's readiness poll confirms the
        // handover.
        reservation.release();
        let inner = SpawnedEpmd::from_installation_relaxed(&otp, port).ok()?;
        Some(Self { inner, port })
    }

    /// Whether the guard still owns a running daemon rather than a
    /// `-daemon` launcher that already exited.
    pub fn owns_running_process(&mut self) -> bool {
        self.inner.owns_running_process()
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
}

// ---------------------------------------------------------------------------
// dreamvm.toml writer
// ---------------------------------------------------------------------------

/// Write a per-node `dreamvm.toml` carrying the node name, cookie, dist port, and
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
    let mut toml = String::new();
    if !code_paths.is_empty() || !start_apps.is_empty() {
        toml.push_str("[project]\n");
        if !code_paths.is_empty() {
            toml.push_str("code_paths = [");
            for (i, p) in code_paths.iter().enumerate() {
                if i > 0 {
                    toml.push_str(", ");
                }
                toml.push_str(&format!("\"{}\"", p.display()));
            }
            toml.push_str("]\n");
        }
        if !start_apps.is_empty() {
            toml.push_str("start_apps = [");
            for (i, a) in start_apps.iter().enumerate() {
                if i > 0 {
                    toml.push_str(", ");
                }
                toml.push_str(&format!("\"{a}\""));
            }
            toml.push_str("]\n");
        }
        toml.push('\n');
    }
    toml.push_str(&format!(
        "[node]\n\
         name = \"{node}\"\n\
         cookie = \"{COOKIE}\"\n\
         port_range = [{dist_port}, {dist_port}]\n\
         epmd = \"{epmd_addr}\"\n\
         seed_nodes = [{seed_list}]\n\
         \n\
         [node.tls]\n\
         cert = \"{cert}\"\n\
         key = \"{key}\"\n\
         ca = \"{ca}\"\n\
         verify = \"mutual\"\n",
        cert = cert.display(),
        key = key.display(),
        ca = ca.display(),
    ));
    let mut f = std::fs::File::create(&path).expect("create dreamvm.toml");
    f.write_all(toml.as_bytes()).expect("write dreamvm.toml");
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

// ---------------------------------------------------------------------------
// Daemon guard
// ---------------------------------------------------------------------------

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
    /// teardown-time diagnostics are flushed to the captured log before the
    /// caller reads it. Falls back to SIGKILL if it lingers. Idempotent: a
    /// second call is a no-op.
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

    /// Wait up to the startup bound for `port` to accept connections.
    ///
    /// # Panics
    ///
    /// Panics when the daemon exits first (with its exit status) or the bound
    /// elapses with the daemon still running.
    pub fn require_listening(&mut self, what: &str, port: u16) {
        self.require_listening_logged(what, port, None);
    }

    /// [`require_listening`](Self::require_listening), appending the tail of the
    /// daemon's log file `log` to the failure message.
    pub fn require_listening_logged(&mut self, what: &str, port: u16, log: Option<&Path>) {
        let log_tail = || {
            log.and_then(|path| std::fs::read_to_string(path).ok())
                .map(|text| {
                    let lines: Vec<&str> = text.lines().collect();
                    let start = lines.len().saturating_sub(40);
                    format!(
                        "\n--- daemon log (last lines) ---\n{}",
                        lines[start..].join("\n")
                    )
                })
                .unwrap_or_default()
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(child) = self.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                panic!(
                    "DREAM daemon {} exited ({status}) before binding its {what} port {port}{}",
                    self.node,
                    log_tail()
                );
            }
            if tcp_connectable(port, Duration::from_millis(250)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "DREAM daemon {} never bound its {what} port {port} within 60s{}",
                self.node,
                log_tail()
            );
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
/// the run's PKI + the temp dir holding the generated `dreamvm.toml`s.
///
/// Field/drop order matters: daemons drop (SIGTERM) before the epmd guard
/// (`-kill`), and the temp dir + PKI outlive both so the `dreamvm.toml` and PEM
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

/// A throwaway directory removed on drop (holds the per-node `dreamvm.toml`s).
pub struct TempDir(tempfile::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("dreamvm-accept-cfg-{tag}-"))
            .tempdir()
            .expect("create cluster temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}

/// Spawn the full 3-node cluster: generate the PKI, start epmd, write per-node
/// `dreamvm.toml`s, and launch three TLS-dist daemons health-gated on `--check`.
///
/// Returns `None` (the caller self-skips, under the acceptance prerequisite
/// policy) when `epmd` or `--check` health-gating is unavailable. A missing
/// `dreamvm` binary panics.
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
    /// The daemon's client-facing HTTPS endpoint port.
    pub fn endpoint(&self) -> u16 {
        self.daemon
            .endpoint_port
            .expect("serving daemon has an endpoint port")
    }

    /// The client-facing HTTPS cert/key paths (shared with the cluster
    /// PKI so the same `tls_client::https_get` works).
    pub fn https_cert(&self) -> (&Path, &Path) {
        (&self.pki.https.cert_pem, &self.pki.https.key_pem)
    }
}

/// Wall-clock bound on one `daemon --check` run.
const CHECK_BUDGET: Duration = Duration::from_secs(60);

/// Run `dreamvm daemon ... --check` on the selected product binary.
///
/// # Panics
///
/// Panics with the command's captured output when it cannot be launched,
/// outlives its bound or rejects the configuration: the binary and
/// configuration were selected by this harness, so rejection is a failure.
fn assert_daemon_check(cmd: &mut Command) {
    let out = dreamvm_test::toolchain::output_bounded(cmd, CHECK_BUDGET);
    assert!(
        out.status.success(),
        "`dreamvm daemon --check` exited {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Wait for the launched daemon's HTTPS endpoint.
///
/// # Panics
///
/// Panics, naming the daemon's exit status when it died, if the endpoint is not
/// connectable within the startup bound: the daemon was launched, so a failed
/// startup is a test failure rather than a missing prerequisite.
fn require_endpoint(mut single: SingleDaemon, log: Option<&Path>) -> SingleDaemon {
    let port = single
        .daemon
        .endpoint_port
        .expect("serving daemon has an endpoint port");
    single
        .daemon
        .require_listening_logged("HTTPS endpoint", port, log);
    single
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
    let bin = dream_cli_bin();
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
    assert_daemon_check(
        Command::new(&bin)
            .arg("daemon")
            .arg("--config")
            .arg(&toml)
            .arg("--sys-config")
            .arg(&sys_config)
            .arg("--check")
            .current_dir(dir.path()),
    );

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

    Some(require_endpoint(
        SingleDaemon {
            daemon: DaemonGuard {
                node: SINGLE_NODE_NAME.to_string(),
                dist_port: 0,
                endpoint_port: Some(https_port),
                child: Some(child),
            },
            pki,
            _dir: dir,
            _epmd: Some(epmd),
        },
        None,
    ))
}

/// Node name used by the single-daemon variant. Hostname matches the
/// cluster naming so the same TLS leaf certs (with `127.0.0.1` SAN +
/// `localhost` DNS) are reusable.
pub const SINGLE_NODE_NAME: &str = "single@127.0.0.1";

/// Diagnostic label for the dist-less single-daemon variant. Not a real
/// node name -- the daemon is configured without one so no dist surface
/// runs.
pub const NO_DIST_LABEL: &str = "no-dist";

/// Spawn a source-backed dist-less daemon serving the Phoenix fixture.
///
/// VM-focused acceptance tests use this path for their short edit loop.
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
    let bin = dream_cli_bin();

    start_no_dist_acceptance_daemon(bin, ebins)
}

fn start_no_dist_acceptance_daemon(bin: PathBuf, ebins: Vec<PathBuf>) -> Option<SingleDaemon> {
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

    // Same --check-validates-the-launch-shape contract as the dist-enabled
    // single-daemon path: pass the launch --sys-config to the health gate.
    assert_daemon_check(
        Command::new(&bin)
            .arg("daemon")
            .arg("--config")
            .arg(&toml)
            .arg("--sys-config")
            .arg(&sys_config)
            .arg("--check")
            .current_dir(dir.path()),
    );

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

    Some(require_endpoint(
        SingleDaemon {
            daemon: DaemonGuard {
                node: NO_DIST_LABEL.to_string(),
                dist_port: 0,
                endpoint_port: Some(https_port),
                child: Some(child),
            },
            pki,
            _dir: dir,
            _epmd: None,
        },
        None,
    ))
}

/// A single dist-less serving daemon booted at an explicit `+S N` scheduler
/// count, with its stdout and stderr captured to a log file the caller can
/// inspect.
///
/// This shape runs a multi-scheduler (`+S N`) serving daemon and makes its
/// delivery diagnostics readable. It matches
/// [`start_single_daemon_no_dist_with_acceptance_app`] except it forces the
/// scheduler count via `DREAMVM_SCHEDULERS` and captures the daemon's log into
/// `<tempdir>/daemon.log` via `DREAMVM_LOG_FILE` (the `tracing` file sink, opened in
/// Rust). An fd-1 `> log 2>&1` redirect came back EMPTY on this serve-loop path
/// because the endpoint boot reopens fd 1; `DREAMVM_LOG_FILE` bypasses fd 1 entirely.
pub struct CapturedDaemon {
    /// The daemon and its PKI, owning the temp dir `log_path` lives in.
    pub single: SingleDaemon,
    /// Path to the daemon's captured stdout+stderr (lives in the guard's temp
    /// dir, so it survives as long as the returned `SingleDaemon`).
    pub log_path: PathBuf,
}

/// Boot a dist-less pinned-residency serving daemon at `+S schedulers` with
/// captured output.
///
/// Returns `None` (a clean SKIP) when the acceptance ebins or the release
/// binary are missing, matching the other starters.
pub fn start_captured_pinned_serving_daemon_at(schedulers: usize) -> Option<CapturedDaemon> {
    let ebins = match acceptance_ebins() {
        Some(e) => e,
        None => {
            unavailable(
                "acceptance ebins are not built; run `just acceptance-fixtures` to provision OTP, Elixir, and dream_acceptance",
            );
            return None;
        }
    };
    let bin = dream_cli_bin();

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

    // `DREAMVM_SCHEDULERS` sets the daemon's BEAM-scheduler thread count (release
    // builds honour it directly; see `resolve_scheduler_count`). The saturation
    // gate needs N>1 to exercise the multi-owner runtime. It does not assert the
    // home of any particular serving process.
    let sched = schedulers.max(1).to_string();

    assert_daemon_check(
        Command::new(&bin)
            .arg("daemon")
            .arg("--config")
            .arg(&toml)
            .arg("--sys-config")
            .arg(&sys_config)
            .arg("--check")
            .env("DREAMVM_SCHEDULERS", &sched)
            // The gate scans delivery diagnostics emitted at `info`. Set this for
            // both the `--check` probe and the real launch below.
            .env("DREAMVM_LOG", "info"),
    );

    // Capture via `DREAMVM_LOG_FILE`, not an fd-1 `> log 2>&1` redirect. On the
    // serve-loop / `--sys-config` / endpoint boot path the daemon's fd 1 is
    // reopened (embedded-OTP io-tree / discard sink), so a stdout redirect comes
    // back empty. `DREAMVM_LOG_FILE`
    // routes the `tracing` fmt layer to a file opened directly in Rust (bypassing
    // fd 1 entirely), so it reliably captures the bridged OTP/Elixir Logger
    // events. The misroute `handle_info` warning and the
    // `removed_failing_handler` cascade route through
    // `backend::emit -> bridge_to_tracing`. A direct spawn makes the recorded
    // child PID the VM, so SIGTERM reaps the node.
    let log_path = dir.path().join("daemon.log");
    let child = Command::new(&bin)
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .arg("--sys-config")
        .arg(&sys_config)
        .env("DREAMVM_SCHEDULERS", &sched)
        // `info` emits Logger misroute events. `DREAMVM_LOG_FILE` puts them in a
        // readable file for the gate.
        .env("DREAMVM_LOG", "info")
        .env("DREAMVM_LOG_FILE", &log_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let child = require(child.ok(), "could not start the captured DREAM daemon")?;

    let single = require_endpoint(
        SingleDaemon {
            daemon: DaemonGuard {
                node: NO_DIST_LABEL.to_string(),
                dist_port: 0,
                endpoint_port: Some(https_port),
                child: Some(child),
            },
            pki,
            _dir: dir,
            _epmd: None,
        },
        Some(&log_path),
    );
    Some(CapturedDaemon { single, log_path })
}

/// Write a dist-less single-node `dreamvm.toml`: no `node = "..."` line,
/// no `[dist]` section, no `[cluster]` section. Just the code path,
/// the boot start_apps list, and the bare minimum the daemon needs to
/// come up dist-less.
fn write_no_dist_node_toml(dir: &Path, code_paths: &[PathBuf], start_apps: &[&str]) -> PathBuf {
    let path = dir.join("dream-no-dist.toml");
    let mut toml = String::new();
    if !code_paths.is_empty() || !start_apps.is_empty() {
        toml.push_str("[project]\n");
        if !code_paths.is_empty() {
            toml.push_str("code_paths = [");
            for (i, p) in code_paths.iter().enumerate() {
                if i > 0 {
                    toml.push_str(", ");
                }
                toml.push_str(&format!("\"{}\"", p.display()));
            }
            toml.push_str("]\n");
        }
        if !start_apps.is_empty() {
            toml.push_str("start_apps = [");
            for (i, a) in start_apps.iter().enumerate() {
                if i > 0 {
                    toml.push_str(", ");
                }
                toml.push_str(&format!("\"{a}\""));
            }
            toml.push_str("]\n");
        }
    }
    let mut f = std::fs::File::create(&path).expect("create dream-no-dist.toml");
    f.write_all(toml.as_bytes())
        .expect("write dream-no-dist.toml");
    path
}

/// Write a single-node `dreamvm.toml`: TLS dist material for the node,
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
    let mut toml = String::new();
    if !code_paths.is_empty() || !start_apps.is_empty() {
        toml.push_str("[project]\n");
        if !code_paths.is_empty() {
            toml.push_str("code_paths = [");
            for (i, p) in code_paths.iter().enumerate() {
                if i > 0 {
                    toml.push_str(", ");
                }
                toml.push_str(&format!("\"{}\"", p.display()));
            }
            toml.push_str("]\n");
        }
        if !start_apps.is_empty() {
            toml.push_str("start_apps = [");
            for (i, a) in start_apps.iter().enumerate() {
                if i > 0 {
                    toml.push_str(", ");
                }
                toml.push_str(&format!("\"{a}\""));
            }
            toml.push_str("]\n");
        }
        toml.push('\n');
    }
    toml.push_str(&format!(
        "[node]\n\
         name = \"{SINGLE_NODE_NAME}\"\n\
         cookie = \"{COOKIE}\"\n\
         port_range = [{dist_port}, {dist_port}]\n\
         epmd = \"{epmd_addr}\"\n\
         seed_nodes = []\n\
         \n\
         [node.tls]\n\
         cert = \"{cert}\"\n\
         key = \"{key}\"\n\
         ca = \"{ca}\"\n\
         verify = \"mutual\"\n",
        cert = cert.display(),
        key = key.display(),
        ca = ca.display(),
    ));
    let mut f = std::fs::File::create(&path).expect("create dream-single.toml");
    f.write_all(toml.as_bytes())
        .expect("write dream-single.toml");
    path
}

/// Spawn a three-node cluster with the Phoenix acceptance app on each node.
/// Each daemon's `dreamvm.toml` carries the OTP, Elixir,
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

fn start_cluster_inner(code_paths: Option<Vec<PathBuf>>) -> Option<Cluster> {
    let bin = dream_cli_bin();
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
    assert_daemon_check(check.arg("--check"));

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

        dist_reservation.release();
        if let Some(reservation) = endpoint_reservation {
            reservation.release();
        }
        let child = Command::new(&bin)
            .args(&launch_args)
            .stdin(Stdio::null())
            // Inherit stdout/stderr so a failing daemon's banner/error is
            // visible in the test output (it is dev tooling; loud is good).
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn();
        let child = require(child.ok(), format!("could not start DREAM daemon {node}"))?;
        let mut daemon = DaemonGuard {
            node: node.to_string(),
            dist_port,
            endpoint_port,
            child: Some(child),
        };
        daemon.require_listening("distribution", dist_port);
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

/// Resolve an Elixir installation from `DREAMVM_ELIXIR_ROOT` or `elixir` on
/// `PATH`. An explicitly selected but incomplete root is a configuration error.
fn discover_elixir_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("DREAMVM_ELIXIR_ROOT").map(PathBuf::from) {
        assert!(
            root.join("lib/elixir/ebin").is_dir(),
            "DREAMVM_ELIXIR_ROOT={} has no lib/elixir/ebin directory",
            root.display()
        );
        return Some(root);
    }

    // One resolver for the fallback, so this cannot pick up DREAM's own
    // `elixir` compatibility entry from PATH.
    let root = dreamvm_test::toolchain::ElixirInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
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

/// Issue a curl GET over HTTP/1.1 with cluster CA verification.
pub fn curl_get(port: u16, ca_pem: &Path, path: &str) -> std::process::Output {
    Command::new("curl")
        .arg("--http1.1")
        .arg("--silent")
        .arg("--show-error")
        .arg("--cacert")
        .arg(ca_pem)
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}{path}"))
        .output()
        .expect("spawn curl")
}

/// Issue a curl POST with a JSON body over HTTP/1.1 with cluster CA verification.
pub fn curl_post_json(port: u16, ca_pem: &Path, path: &str, body: &str) -> std::process::Output {
    Command::new("curl")
        .arg("--http1.1")
        .arg("--silent")
        .arg("--show-error")
        .arg("--cacert")
        .arg(ca_pem)
        .arg("-H")
        .arg("Content-Type: application/json")
        .arg("-d")
        .arg(body)
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}{path}"))
        .output()
        .expect("spawn curl")
}

/// Decode a non-empty Erlang charlist that `cluster rpc` printed as
/// `[104,105]` into a Rust String.
pub fn decode_charlist(rendered: &str) -> Option<String> {
    let codes = rendered.trim().strip_prefix('[')?.strip_suffix(']')?;
    codes
        .split(',')
        .map(|code| code.trim().parse::<u32>().ok().and_then(char::from_u32))
        .collect()
}

/// Decode a term that `cluster rpc` printed (`io_lib:write/1` syntax).
pub fn parse_reply(reply: &str) -> Result<erly_etf::Term, String> {
    dreamvm_test::harness::parse_term_notation(reply)
        .map_err(|e| format!("unparseable reply {reply:?}: {e:?}"))
}

/// A proper list of atoms, as the names of an `erlang:nodes()` reply. Quoted
/// names stay whole; anything else is rejected.
pub fn atom_list(reply: &str) -> Result<Vec<String>, String> {
    use erly_etf::Term;
    let term = parse_reply(reply)?;
    match &term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if **tail == Term::Nil => elements
            .iter()
            .map(|e| match e {
                Term::Atom(a) => Ok(a.as_str().to_owned()),
                other => Err(format!("not an atom in {reply:?}: {other:?}")),
            })
            .collect(),
        other => Err(format!("not a proper list in {reply:?}: {other:?}")),
    }
}

/// The rows of a `net_adm:names/0` reply, exactly `{ok, [{Name, Port}]}` with
/// each name a charlist, as `(name, port)`.
pub fn names_rows(reply: &str) -> Result<Vec<(String, u16)>, String> {
    use erly_etf::Term;
    let int = |t: &Term| match t {
        Term::SmallInteger(n) => Some(i64::from(*n)),
        Term::Integer(n) => Some(i64::from(*n)),
        _ => None,
    };
    let term = parse_reply(reply)?;
    let Term::Tuple(outer) = &term else {
        return Err(format!("not a tuple: {reply:?}"));
    };
    let [Term::Atom(ok), rows] = outer.as_slice() else {
        return Err(format!("not a two-element {{ok, Rows}} tuple: {reply:?}"));
    };
    if ok.as_str() != "ok" {
        return Err(format!("not an ok reply: {reply:?}"));
    }
    let elements = match rows {
        Term::Nil => &[][..],
        Term::List { elements, tail } if **tail == Term::Nil => elements,
        _ => return Err(format!("rows are not a proper list: {reply:?}")),
    };
    elements
        .iter()
        .map(|row| {
            let Term::Tuple(pair) = row else {
                return Err(format!("row is not a tuple: {row:?}"));
            };
            let [name, port] = pair.as_slice() else {
                return Err(format!("row is not a pair: {row:?}"));
            };
            let name: String = match name {
                Term::List { elements, tail } if **tail == Term::Nil => elements
                    .iter()
                    .map(|c| int(c).and_then(|c| u8::try_from(c).ok()).map(char::from))
                    .collect::<Option<_>>()
                    .ok_or_else(|| format!("name is not a charlist: {name:?}"))?,
                _ => return Err(format!("name is not a charlist: {name:?}")),
            };
            let port = int(port)
                .and_then(|p| u16::try_from(p).ok())
                .ok_or_else(|| format!("port is not a u16: {port:?}"))?;
            Ok((name, port))
        })
        .collect()
}

/// Whether a term that `cluster rpc` printed contains the
/// atom `atom`, bare or quoted, as a whole token, so `connected` does not
/// match `send_never_connected`.
pub fn has_atom(reply: &str, atom: &str) -> bool {
    reply.contains(&format!("'{atom}'"))
        || reply
            .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '@' | '.')))
            .any(|token| token == atom)
}

/// The first atom in a term that `cluster rpc` printed.
pub fn first_atom(reply: &str) -> Option<&str> {
    reply
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '@' | '.')))
        .find(|token| token.starts_with(|c: char| c.is_ascii_lowercase()))
}

// ---------------------------------------------------------------------------
// OTP-oracle batteries
// ---------------------------------------------------------------------------

/// Exit code an oracle escript uses to report that its peer nodes could not
/// start (a missing prerequisite, as opposed to a failed oracle).
pub const ORACLE_PEER_START_FAILED: i32 = 2;

/// Wall-clock bound on one oracle escript, which boots peer nodes.
const ORACLE_BUDGET: Duration = Duration::from_secs(180);

/// Decode a `key=value|key=value` battery line.
///
/// # Errors
///
/// Returns a message for a record without `=`, an empty key or a duplicate key.
pub fn parse_battery(line: &str) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut map = std::collections::BTreeMap::new();
    for record in line.split('|') {
        let (key, value) = record
            .split_once('=')
            .filter(|(k, _)| !k.is_empty())
            .ok_or_else(|| format!("malformed battery record {record:?} in {line:?}"))?;
        if map.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!("duplicate battery key {key:?} in {line:?}"));
        }
    }
    Ok(map)
}

/// Run an OTP oracle escript and decode its last stdout line as a battery
/// holding exactly `keys`.
///
/// Returns `None` (after the prerequisite policy's skip or strict failure) only
/// when the script exits [`ORACLE_PEER_START_FAILED`].
///
/// # Panics
///
/// Panics when the escript cannot be launched, outlives its bound, fails any
/// other way, or prints a battery that is malformed or lacks exactly `keys`.
pub fn run_oracle_battery(
    context: &str,
    escript_bin: &Path,
    escript: &Path,
    keys: &[&str],
) -> Option<std::collections::BTreeMap<String, String>> {
    let out = dreamvm_test::toolchain::output_bounded(
        Command::new(escript_bin).arg(escript),
        ORACLE_BUDGET,
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.code() == Some(ORACLE_PEER_START_FAILED) {
        unavailable(format!(
            "{context}: the OTP oracle could not start its peer nodes: {}",
            stderr.trim()
        ));
        return None;
    }
    assert!(
        out.status.success(),
        "{context}: the OTP oracle failed with {:?}\nstdout: {stdout}\nstderr: {stderr}",
        out.status.code()
    );
    let line = stdout
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or_else(|| panic!("{context}: the OTP oracle printed nothing\nstderr: {stderr}"));
    let battery = parse_battery(line)
        .unwrap_or_else(|e| panic!("{context}: OTP oracle output undecodable: {e}"));
    let got: Vec<&str> = battery.keys().map(String::as_str).collect();
    let mut want = keys.to_vec();
    want.sort_unstable();
    assert_eq!(
        got, want,
        "{context}: OTP oracle battery keys; output {line:?}"
    );
    Some(battery)
}
