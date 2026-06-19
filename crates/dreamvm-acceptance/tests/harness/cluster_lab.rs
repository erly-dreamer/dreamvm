//! ClusterLab: a reusable 2-(or-N-)live-DREAM-daemon harness with a control
//! plane.
//!
//! # Why this exists
//!
//! The dist-only e2e tests (`r5b_dist_app_placement`, `global_converge`,
//! `r6_dist_app_failover`) each re-roll the IDENTICAL 2-daemon boot scaffolding:
//! discover the mise OTP root, collect the OTP ebin dirs, locate the
//! `dreamvm-cli` binary, grab free ports, write a per-node `dream.toml` pointing
//! every node at one shared embedded EPMD (`epmd_mode = "auto"`: the first
//! daemon binds the ephemeral EPMD port, the rest register against it -- no
//! external `epmd`), spawn the daemons, and shell out to the fixed
//! `dreamvm-cli cluster <verb>` probes to drive them over the real dist wire.
//!
//! ClusterLab lifts that scaffolding into one reusable place. The control plane
//! is the generic `dreamvm-cli cluster rpc <node> <Mod> <Fun> [--arg ...]` verb:
//! a transient hidden node dials a daemon and issues a single `rpc:call` over
//! the real dist connection (no local scheduler), exactly the machinery the
//! fixed verbs (`status` / `app-status` / `global-converge`) are
//! specialisations of.
//!
//! # Scope (increment 1)
//!
//! Only the `Dream` node kind: two (or more) real `dreamvm-cli daemon` OS
//! processes. The differential C-BEAM-peer kind (boot a real `erl` node
//! alongside the DREAM daemons and assert byte-for-byte parity) is a follow-up
//! (`// TODO CBeam`). The r5b/r6/global_converge consolidation onto ClusterLab
//! is a LATER increment too; those tests stay untouched for now.
//!
//! # Self-skip convention
//!
//! [`ClusterLab::boot`] returns `None` (the caller self-skips green, printing
//! why) when the mise OTP 29.0.1 toolchain or the `dreamvm-cli` binary is
//! absent -- a headless box without the toolchain must not fail the suite. Same
//! pattern as `r5b_dist_app_placement`.

#![allow(dead_code)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The shared cluster cookie every ClusterLab daemon + the probes use.
pub const COOKIE: &str = "clusterlabcookie";

// ---------------------------------------------------------------------------
// Toolchain + binary discovery (self-skip)  -- dist-only shape, lifted from
// r5b_dist_app_placement.rs (these are NOT in harness/mod.rs, which targets the
// 3-node TLS Phoenix cluster against an external epmd).
// ---------------------------------------------------------------------------

/// The mise OTP 29.0.1 install root, or `None` (skip) when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Collect every `lib/<app>/ebin` directory under the OTP root.
fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(otp_root.join("lib")) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

/// Locate the `dreamvm-cli` binary. Prefers `DREAM_CLI_BIN`, then the binary
/// sitting next to this test's own target dir (debug or release), so the
/// default `cargo test` (debug) finds it. Mirrors r5b's discovery, which is
/// debug-aware -- unlike `harness::dream_cli_bin`, which only finds the release
/// binary the `just acceptance` recipe builds.
fn dream_cli_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DREAM_CLI_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    // <target>/<profile>/deps/<test> -> <target>/<profile>
    let profile_dir = exe.parent()?.parent()?;
    let here = profile_dir.join("dreamvm-cli");
    if here.is_file() {
        return Some(here);
    }
    // Sibling profile (debug test asking for the release binary or vice versa).
    let target = profile_dir.parent()?;
    for profile in ["release", "debug"] {
        let candidate = target.join(profile).join("dreamvm-cli");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// An OS-assigned free TCP port.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

// ---------------------------------------------------------------------------
// Throwaway temp dir (per-node dream.toml / sys.config), removed on drop.
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-clusterlab-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create cluster_lab temp dir");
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

// ---------------------------------------------------------------------------
// Daemon guard: one running `dreamvm-cli daemon`, SIGTERM'd (then killed) on
// drop. Same teardown contract as the existing DaemonGuards.
// ---------------------------------------------------------------------------

struct DaemonGuard {
    child: Option<Child>,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = Command::new("kill")
                .arg("-TERM")
                .arg(child.id().to_string())
                .status();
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
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Node specification
// ---------------------------------------------------------------------------

/// Which kind of node to boot. Increment 1 is `Dream`-only; the C-BEAM
/// differential peer is a follow-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A real `dreamvm-cli daemon` OS process.
    Dream,
    // TODO CBeam: a real `erl` node booted alongside the DREAM daemons so a
    // test can drive the same RPC against both and assert byte-for-byte
    // parity (the ADR-0008 differential peer). Not implemented in increment 1.
}

/// How to boot one node in the lab.
#[derive(Debug, Clone)]
pub struct NodeSpec {
    /// The node name (`name@host`, e.g. `n1@127.0.0.1`).
    pub name: String,
    /// The node kind (increment 1: always [`NodeKind::Dream`]).
    pub kind: NodeKind,
    /// OTP applications to `application:ensure_all_started/1` on boot
    /// (`[boot] start_apps`). `["kernel", "stdlib"]` is the baseline.
    pub start_apps: Vec<String>,
    /// An optional Erlang-term `sys.config` body. When `Some`, it is written to
    /// a per-node file and passed via `--sys-config` (the distributed-app
    /// placement / sync_nodes shape uses this; the plain kernel/stdlib shape
    /// leaves it `None`).
    pub sys_config: Option<String>,
    /// Extra ebin directories to add to the node's code path on top of the OTP
    /// ebins (e.g. a materialised app ebin).
    pub extra_ebins: Vec<PathBuf>,
}

impl NodeSpec {
    /// A `Dream` node running `[kernel, stdlib]` with no sys.config / extra
    /// ebins -- the baseline shape the smoke test uses.
    pub fn dream(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: NodeKind::Dream,
            start_apps: vec!["kernel".to_owned(), "stdlib".to_owned()],
            sys_config: None,
            extra_ebins: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// The lab
// ---------------------------------------------------------------------------

/// A live multi-daemon DREAM cluster with a generic RPC control plane.
///
/// Field/drop order matters: the daemons (which SIGTERM on drop) come before
/// the temp dir, so the `dream.toml` / `sys.config` files outlive the daemons'
/// whole life. The embedded EPMD lives inside the first daemon (`epmd_mode =
/// "auto"`), so dropping the daemons drops the EPMD -- there is no separate
/// EPMD process to tear down for the DREAM-DREAM shape.
pub struct ClusterLab {
    /// The `dreamvm-cli` binary all probes shell out to.
    bin: PathBuf,
    /// The shared embedded-EPMD address (`127.0.0.1:<port>`) the probes pass via
    /// `--epmd-address` so a peer's dist port resolves.
    epmd_addr: String,
    /// The node names, in spec order.
    node_names: Vec<String>,
    /// The running daemons, in spec order. Dropped (SIGTERM) before `_dir`.
    daemons: Vec<DaemonGuard>,
    _dir: TempDir,
}

impl ClusterLab {
    /// Boot the cluster from `specs`. Returns `None` (the caller self-skips
    /// green) when the mise OTP toolchain or the `dreamvm-cli` binary is absent,
    /// or a daemon could not be spawned.
    ///
    /// All nodes share ONE embedded EPMD on a fixed ephemeral port: the first to
    /// boot binds it (`epmd_mode = "auto"`), the rest register against it. No
    /// external `epmd` is started for the DREAM-DREAM shape.
    pub fn boot(specs: &[NodeSpec]) -> Option<Self> {
        // Increment 1: Dream-only. A non-Dream spec is a programming error in
        // the harness's current scope -- fail loud rather than silently skip.
        for spec in specs {
            assert_eq!(
                spec.kind,
                NodeKind::Dream,
                "ClusterLab increment 1 supports only NodeKind::Dream (got {:?} for {}). \
                 The C-BEAM differential peer is a follow-up.",
                spec.kind,
                spec.name
            );
        }

        let Some(otp_root) = mise_otp_root() else {
            eprintln!(
                "SKIP ClusterLab::boot: mise OTP 29.0.1 not installed. \
                 Run `mise install` to provision the pinned toolchain."
            );
            return None;
        };
        let Some(bin) = dream_cli_bin() else {
            eprintln!(
                "SKIP ClusterLab::boot: `dreamvm-cli` binary not found next to the \
                 test target. Build it with `cargo build -p dreamvm-cli`."
            );
            return None;
        };

        let otp_ebins = collect_otp_ebin_dirs(&otp_root);
        let dir = TempDir::new("boot");

        // One shared embedded EPMD port for the whole cluster.
        let epmd_port = free_port();
        let epmd_addr = format!("127.0.0.1:{epmd_port}");

        let node_names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();

        let mut daemons = Vec::with_capacity(specs.len());
        for spec in specs {
            // The node's code path: the OTP ebins (so application_controller /
            // gen_server / supervisor auto-load) + any caller-supplied extras.
            let mut code_paths = otp_ebins.clone();
            code_paths.extend(spec.extra_ebins.iter().cloned());

            // Seed the node at every OTHER node so the cluster forms.
            let seeds: Vec<String> = node_names
                .iter()
                .filter(|n| n.as_str() != spec.name)
                .cloned()
                .collect();

            let toml = write_dream_toml(
                dir.path(),
                &spec.name,
                free_port(),
                &epmd_addr,
                &code_paths,
                &seeds,
                &spec.start_apps,
            );
            let sys_config = spec
                .sys_config
                .as_ref()
                .map(|body| write_sys_config(dir.path(), &spec.name, body));

            let guard = match spawn_daemon(&bin, &toml, sys_config.as_deref()) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!(
                        "SKIP ClusterLab::boot: could not spawn daemon {}: {e}",
                        spec.name
                    );
                    return None;
                }
            };
            daemons.push(guard);
        }

        Some(Self {
            bin,
            epmd_addr,
            node_names,
            daemons,
            _dir: dir,
        })
    }

    /// The node names, in boot order.
    pub fn node_names(&self) -> &[String] {
        &self.node_names
    }

    /// Issue a generic `rpc:call(M, F, Args)` against `node` over the real dist
    /// wire (via the `dreamvm-cli cluster rpc` control plane) and return the
    /// reply term's printed form. Shells out exactly as r5b's
    /// `query_app_status` shells out to `cluster app-status`.
    ///
    /// `args` are SIMPLE term tokens (atoms / base-10 integers / `"strings"`);
    /// the verb parses them. Returns `Err` on a failed dial / non-zero exit.
    pub fn rpc(&self, node: &str, m: &str, f: &str, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new(&self.bin);
        cmd.arg("cluster")
            .arg("rpc")
            .arg(node)
            .arg(m)
            .arg(f)
            .arg("--name")
            .arg("clusterlab_probe@127.0.0.1")
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr);
        for a in args {
            cmd.arg("--arg").arg(a);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("cluster rpc on {node} failed to spawn: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cluster rpc {m}:{f} on {node} exited {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if line.is_empty() {
            return Err(format!("cluster rpc {m}:{f} on {node} produced no output"));
        }
        Ok(line)
    }

    /// `ping` a node via the fixed `cluster ping` verb. Returns `true` on
    /// `pong`, `false` otherwise (a failed dial is `pang`).
    pub fn ping(&self, node: &str) -> bool {
        let out = Command::new(&self.bin)
            .arg("cluster")
            .arg("ping")
            .arg(node)
            .arg("--name")
            .arg("clusterlab_probe@127.0.0.1")
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr)
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).trim() == "pong",
            Err(_) => false,
        }
    }

    /// The node names `node`'s connection enumerates (via the fixed `cluster
    /// nodes` verb): one name per output line.
    pub fn nodes(&self, node: &str) -> Vec<String> {
        let out = Command::new(&self.bin)
            .arg("cluster")
            .arg("nodes")
            .arg(node)
            .arg("--name")
            .arg("clusterlab_probe@127.0.0.1")
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr)
            .output();
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// `app-status` of `app` on `node` via the fixed `cluster app-status` verb:
    /// `running` / `loaded` / `absent`, or `None` on a failed dial.
    pub fn app_status(&self, app: &str, node: &str) -> Option<String> {
        let out = Command::new(&self.bin)
            .arg("cluster")
            .arg("app-status")
            .arg(app)
            .arg(node)
            .arg("--name")
            .arg("clusterlab_probe@127.0.0.1")
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!line.is_empty()).then_some(line)
    }

    /// Poll [`Self::app_status`] until it returns `want` or the deadline passes.
    /// Returns the last observed status (so a mismatch is visible to the
    /// caller's assertion). Placement settles after the cluster forms, so a
    /// short poll absorbs the boot + handshake latency.
    pub fn await_app_status(
        &self,
        app: &str,
        node: &str,
        want: &str,
        timeout: Duration,
    ) -> Option<String> {
        let deadline = Instant::now() + timeout;
        let mut last = None;
        loop {
            if let Some(status) = self.app_status(app, node) {
                if status == want {
                    return Some(status);
                }
                last = Some(status);
            }
            if Instant::now() >= deadline {
                return last;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

// ---------------------------------------------------------------------------
// Config writers (dist-only shape, lifted from r5b/r6 -- NOT the TLS shape in
// harness/mod.rs)
// ---------------------------------------------------------------------------

/// Write a per-node `dream.toml`: node name, cookie, dist port, the shared
/// embedded-EPMD address (`epmd_mode = "auto"`), code path, seed nodes, and
/// `[boot] start_apps`. The node-name suffix tags the file so a multi-node
/// boot writes distinct files.
fn write_dream_toml(
    dir: &Path,
    node: &str,
    dist_port: u16,
    epmd_addr: &str,
    code_paths: &[PathBuf],
    seeds: &[String],
    start_apps: &[String],
) -> PathBuf {
    let tag = node.split('@').next().unwrap_or(node);
    let path = dir.join(format!("dream-{tag}.toml"));
    let code_list = code_paths
        .iter()
        .map(|p| format!("\"{}\"", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let seed_list = seeds
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let app_list = start_apps
        .iter()
        .map(|a| format!("\"{a}\""))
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
         epmd_mode = \"auto\"\n\
         \n\
         [cluster]\n\
         seed_nodes = [{seed_list}]\n\
         \n\
         [code]\n\
         paths = [{code_list}]\n\
         \n\
         [boot]\n\
         start_apps = [{app_list}]\n",
    );
    let mut f = std::fs::File::create(&path).expect("create dream.toml");
    f.write_all(toml.as_bytes()).expect("write dream.toml");
    path
}

/// Write a per-node `sys.config` carrying the caller-supplied Erlang-term body.
fn write_sys_config(dir: &Path, node: &str, body: &str) -> PathBuf {
    let tag = node.split('@').next().unwrap_or(node);
    let path = dir.join(format!("sys-{tag}.config"));
    let mut f = std::fs::File::create(&path).expect("create sys.config");
    f.write_all(body.as_bytes()).expect("write sys.config");
    path
}

/// Spawn one `dreamvm-cli daemon` with the given config, optionally passing a
/// `--sys-config`. Inherits stdout/stderr so a failing daemon's banner/error is
/// visible in the test output (dev tooling: loud is good).
fn spawn_daemon(
    bin: &Path,
    toml: &Path,
    sys_config: Option<&Path>,
) -> std::io::Result<DaemonGuard> {
    let mut cmd = Command::new(bin);
    cmd.arg("daemon").arg("--config").arg(toml);
    if let Some(sys) = sys_config {
        cmd.arg("--sys-config").arg(sys);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    Ok(DaemonGuard { child: Some(child) })
}
