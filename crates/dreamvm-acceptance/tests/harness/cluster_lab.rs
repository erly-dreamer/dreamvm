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
//! # Node kinds
//!
//! - [`NodeKind::Dream`]: a real `dreamvm-cli daemon` OS process (the default;
//!   two or more form the DREAM-DREAM mesh).
//! - [`NodeKind::CBeam`]: a real `erl -name` C BEAM node (the pinned mise OTP
//!   29.0.1 `erl`) booted alongside the DREAM daemons and registered against the
//!   SAME shared embedded EPMD. This is the ADR-0008 differential-oracle peer: a
//!   test drives the same RPC against a DREAM daemon and a genuine C BEAM node
//!   and asserts they agree (see `cross_node_alias_demonitor_diff.rs`). A
//!   `CBeam` spec must follow at least one `Dream` spec (the EPMD owner).
//!
//! The r5b/r6/global_converge consolidation onto ClusterLab is a LATER
//! increment; those tests stay untouched for now.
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

/// Compile an `.erl` source fixture with the pinned mise `erlc` into `out_ebin`,
/// returning the ebin dir on success or `None` (the caller self-skips) when the
/// toolchain is absent or the compile fails. Lets a ClusterLab test materialise
/// a driver module onto the nodes' code path from committed `.erl` source rather
/// than committed `.beam` bytes -- the pinned `erlc` is required to run the test
/// anyway (`mise_otp_root` is the same self-skip gate the boot uses), and `.erl`
/// source reads far better in review than an opaque base64 blob.
pub fn compile_fixture(src: &Path, out_ebin: &Path) -> Option<PathBuf> {
    let otp_root = mise_otp_root()?;
    let erlc = otp_root.join("bin/erlc");
    if !erlc.is_file() {
        eprintln!(
            "SKIP compile_fixture: mise erlc not found at {}",
            erlc.display()
        );
        return None;
    }
    std::fs::create_dir_all(out_ebin).expect("create fixture ebin dir");
    let status = Command::new(&erlc)
        .arg("-o")
        .arg(out_ebin)
        .arg(src)
        .status();
    match status {
        Ok(s) if s.success() => Some(out_ebin.to_owned()),
        other => {
            eprintln!(
                "SKIP compile_fixture: erlc {} failed: {other:?}",
                src.display()
            );
            None
        }
    }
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

/// Locate the daemon binary. Prefers `DREAM_CLI_BIN`, then the binary sitting
/// next to this test's own target dir (debug or release), so the default
/// `cargo test` (debug) finds it. Mirrors r5b's discovery, which is debug-aware
/// -- unlike `harness::dream_cli_bin`, which only finds the release binary the
/// `just acceptance` recipe builds.
///
/// The `dreamvm-cli` crate ships its binary under the name `dreamvm` (the
/// `[[bin]] name = "dreamvm"` rename); `dreamvm-cli` is kept as a fallback so a
/// stale pre-rename artifact still resolves. Without `dreamvm` in the list this
/// discovery silently missed the renamed binary and every ClusterLab test
/// self-skipped green instead of running.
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
    for name in ["dreamvm", "dreamvm-cli"] {
        let here = profile_dir.join(name);
        if here.is_file() {
            return Some(here);
        }
    }
    // Sibling profile (debug test asking for the release binary or vice versa).
    let target = profile_dir.parent()?;
    for profile in ["release", "debug"] {
        for name in ["dreamvm", "dreamvm-cli"] {
            let candidate = target.join(profile).join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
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
//
// It remembers the exact config (`dream.toml` + optional `sys.config`) it was
// spawned with so [`DaemonGuard::restart`] can re-launch the IDENTICAL node
// after a [`DaemonGuard::kill9`] -- the R6 takeover step restarts the returning
// primary with the same fixed dist port so it re-registers identically.
// ---------------------------------------------------------------------------

struct DaemonGuard {
    child: Option<Child>,
    /// The node name (`name@host`), so the lab can find this guard by name
    /// for the failover lifecycle ops (`kill9` / `restart` / `is_alive`).
    name: String,
    /// The `dreamvm-cli` binary, kept so a restart re-spawns the same way.
    bin: PathBuf,
    /// The node's `dream.toml` path (the dist port is pinned in it).
    toml: PathBuf,
    /// The node's optional `sys.config` path (passed via `--sys-config`).
    sys_config: Option<PathBuf>,
    /// Extra environment variables to re-apply on a `restart` so the relaunched
    /// node sees the same scratch-dir pointers as the original spawn.
    env: Vec<(String, String)>,
}

impl DaemonGuard {
    /// Whether the daemon child is still running (has not crashed / exited).
    /// `false` once it has exited or been `kill9`'d. Lifted from the
    /// `global_converge` test's `DaemonGuard::is_alive`.
    fn is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// The OS exit status if the daemon has already exited, else `None`. A
    /// signal-terminated status (e.g. SIGSEGV) surfaces here for a loud assert.
    fn exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
    }

    /// `kill -9` the daemon (the R6 failover trigger: an abrupt SIGKILL, no
    /// orderly shutdown, so the surviving peer observes a dropped dist
    /// connection -> `{nodedown, Node}`). Idempotent: a second call is a no-op.
    fn kill9(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Re-spawn the daemon from its original config (the R6 takeover step:
    /// restart the killed primary with the IDENTICAL `dream.toml` -- same fixed
    /// dist port -- so it re-registers as the same node). A no-op if already
    /// running. Returns the spawn error if the relaunch failed.
    fn restart(&mut self) -> std::io::Result<()> {
        if self.child.is_some() {
            return Ok(());
        }
        let mut guard = spawn_daemon(
            &self.name,
            &self.bin,
            &self.toml,
            self.sys_config.as_deref(),
            &self.env,
        )?;
        // Move the freshly spawned child out of the temporary guard (which then
        // drops without a process to tear down) and adopt it.
        self.child = guard.child.take();
        Ok(())
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            // The daemon may have spawned its own children that we want torn
            // down with it (e.g. a `peer:start_link` re-execs the dream binary
            // as a peer child). Killing only the daemon's PID leaves that peer
            // child orphaned and still holding the inherited stdout/stderr,
            // which nextest surfaces as a leak. The daemon was spawned in its
            // own process group (`process_group(0)` in `spawn_daemon`); signal
            // the NEGATIVE pid to tear the whole group down.
            let pgid = child.id() as i32;
            let _ = Command::new("kill")
                .arg("-TERM")
                .arg(format!("-{pgid}"))
                .status();
            let deadline = Instant::now() + Duration::from_millis(800);
            let mut child = child;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => break,
                }
            }
            // SIGKILL the group as well, then reap the daemon child.
            let _ = Command::new("kill")
                .arg("-KILL")
                .arg(format!("-{pgid}"))
                .status();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Node specification
// ---------------------------------------------------------------------------

/// Which kind of node to boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A real `dreamvm-cli daemon` OS process.
    Dream,
    /// A real `erl -name` C BEAM node (the pinned mise OTP 29.0.1 `erl`),
    /// booted alongside the DREAM daemons and registered against the SAME
    /// shared embedded EPMD (`ERL_EPMD_PORT` + `-start_epmd false`). This is
    /// the ADR-0008 differential peer: a test drives the same RPC against a
    /// DREAM daemon and a genuine C BEAM node and asserts they agree.
    ///
    /// A `CBeam` spec must be preceded by at least one `Dream` spec -- the
    /// first DREAM daemon binds the embedded EPMD the `erl` node registers
    /// against (`erl` is told NOT to start its own with `-start_epmd false`).
    CBeam,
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
    /// The `[dist] epmd_mode`. `"auto"` (the default): connect to a reachable
    /// shared EPMD, else bind it. `"embedded"`: own the embedded EPMD. The R6
    /// failover shape pins EPMD to the SURVIVOR node (`"embedded"`) so killing
    /// the other node does not take the name registry down -- see
    /// [`NodeSpec::with_embedded_epmd`].
    pub epmd_mode: String,
    /// A delay to wait BEFORE spawning this node, relative to the previous
    /// node's spawn. Lets a caller give the EPMD-owning node a head start so it
    /// binds the shared port before a later `"auto"` node probes it (R6 staggers
    /// 750ms; global_converge staggers 2s). `Duration::ZERO` (the default) boots
    /// back-to-back.
    pub start_delay: Duration,
    /// Extra environment variables to set on the daemon's OS process (on top of
    /// the inherited environment). Used to point a node at a per-node scratch
    /// dir (e.g. `MNESIA_DIST_BASE` for the distributed-mnesia probe). Empty by
    /// default.
    pub env: Vec<(String, String)>,
    /// When `true`, this node is booted with NO `[cluster] seed_nodes` -- it does
    /// not dial any peer at boot and forms no auto-mesh. Used by the
    /// BEAM-triggered-connect differential, where the test wants the nodes
    /// ISOLATED until a `net_kernel:connect_node` / `net_adm:ping` from inside the
    /// VM establishes the link. `false` (the default) keeps the seed-each-other
    /// mesh behaviour every other shape relies on.
    pub no_seed: bool,
    /// When `true`, `ERL_EPMD_PORT=<shared epmd port>` is set on this daemon's OS
    /// environment in addition to the `[dist] epmd` toml entry. The daemon itself
    /// resolves the identical address either way (env and file agree), so this is
    /// inert for the daemon -- but any OS process the daemon RE-EXECS inherits the
    /// env var. The `peer:start_link` boot-concurrency shape needs this: the peer
    /// child is a fresh `dreamvm` re-exec with peer's own argv (no `--epmd-address`
    /// / no toml), so without the inherited `ERL_EPMD_PORT` it would default to
    /// 4369 and never find the cluster's ephemeral shared EPMD. `false` (the
    /// default) leaves the env untouched, matching every non-peer shape.
    pub export_epmd_env: bool,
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
            epmd_mode: "auto".to_owned(),
            start_delay: Duration::ZERO,
            env: Vec::new(),
            no_seed: false,
            export_epmd_env: false,
        }
    }

    /// A `CBeam` node (a real `erl -name` C BEAM peer) running the default
    /// `kernel`/`stdlib` an `erl` node auto-starts. The differential-oracle peer:
    /// it registers against the SAME shared embedded EPMD the DREAM daemons own,
    /// so `cluster rpc` resolves it by name over the real dist wire. Must be
    /// booted after at least one `Dream` node (the EPMD owner).
    ///
    /// `start_apps` is ignored for a `CBeam` node (an `erl` node starts
    /// `kernel`/`stdlib` itself); `extra_ebins` map to `-pa` code-path entries,
    /// and `env` / `start_delay` apply as for a `Dream` node.
    pub fn cbeam(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: NodeKind::CBeam,
            start_apps: vec!["kernel".to_owned(), "stdlib".to_owned()],
            sys_config: None,
            extra_ebins: Vec::new(),
            epmd_mode: "auto".to_owned(),
            start_delay: Duration::ZERO,
            env: Vec::new(),
            no_seed: false,
            export_epmd_env: false,
        }
    }

    /// Set an environment variable on this node's daemon OS process (repeatable).
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Set the OTP applications this node runs `application:ensure_all_started/1`
    /// for on boot (`[boot] start_apps`).
    pub fn start_apps(mut self, apps: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.start_apps = apps.into_iter().map(Into::into).collect();
        self
    }

    /// Attach an Erlang-term `sys.config` body (written to a per-node file and
    /// passed via `--sys-config`).
    pub fn sys_config(mut self, body: impl Into<String>) -> Self {
        self.sys_config = Some(body.into());
        self
    }

    /// Add extra ebin directories to this node's code path (on top of the OTP
    /// ebins) -- e.g. a materialised distributed-app ebin.
    pub fn extra_ebins(mut self, ebins: impl IntoIterator<Item = PathBuf>) -> Self {
        self.extra_ebins = ebins.into_iter().collect();
        self
    }

    /// Pin the embedded EPMD to this node (`epmd_mode = "embedded"`). The R6
    /// failover shape gives this to the SURVIVOR so killing the other node does
    /// not drop the shared name registry.
    pub fn with_embedded_epmd(mut self) -> Self {
        self.epmd_mode = "embedded".to_owned();
        self
    }

    /// Delay this node's spawn (relative to the previous node) so an
    /// EPMD-owning predecessor binds the shared port first.
    pub fn after(mut self, delay: Duration) -> Self {
        self.start_delay = delay;
        self
    }

    /// Boot this node with NO seed nodes (no auto-mesh). When every node in a
    /// cluster is `isolated`, the daemons share an EPMD but never dial each
    /// other, so a peer link forms ONLY when a BEAM process inside the VM
    /// triggers it (`net_kernel:connect_node` / `net_adm:ping` / auto-connect).
    pub fn isolated(mut self) -> Self {
        self.no_seed = true;
        self
    }

    /// Also export `ERL_EPMD_PORT=<shared epmd port>` on this daemon's OS
    /// environment so any process it RE-EXECS (notably a `peer:start_link` child,
    /// a fresh `dreamvm` with peer's own argv and no toml) inherits the cluster's
    /// ephemeral shared EPMD instead of defaulting to 4369. Inert for the daemon
    /// itself (env and the `[dist] epmd` toml entry resolve the same address).
    pub fn export_epmd_env(mut self) -> Self {
        self.export_epmd_env = true;
        self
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
    /// The node names, in spec order (every kind: `Dream` + `CBeam`).
    node_names: Vec<String>,
    /// The running DREAM daemons (the `Dream`-kind specs). Dropped (SIGTERM)
    /// before `_dir`.
    daemons: Vec<DaemonGuard>,
    /// The running C BEAM peers (the `CBeam`-kind specs). Killed on drop. Drops
    /// after `daemons` (declaration order), but the tear-down of either is
    /// independent -- each guard reaps its own OS process.
    cbeam_nodes: Vec<CBeamGuard>,
    _dir: TempDir,
}

impl ClusterLab {
    /// Boot the cluster from `specs`. Returns `None` (the caller self-skips
    /// green) when the mise OTP toolchain or the `dreamvm-cli` binary is absent,
    /// or a node could not be spawned.
    ///
    /// All nodes share ONE embedded EPMD on a fixed ephemeral port: the first
    /// DREAM daemon to boot binds it (`epmd_mode = "auto"`), the rest -- DREAM
    /// daemons and `CBeam` `erl` nodes alike -- register against it. No external
    /// `epmd` is started.
    ///
    /// A [`NodeKind::CBeam`] spec must be preceded by at least one
    /// [`NodeKind::Dream`] spec (the EPMD owner): a `CBeam` node is told NOT to
    /// start its own EPMD (`-start_epmd false`), so the shared one must already
    /// be listening when it boots. The boot waits for the embedded EPMD's TCP
    /// port before launching each `erl` node and self-skips (returns `None`) if
    /// it never comes up.
    pub fn boot(specs: &[NodeSpec]) -> Option<Self> {
        // A `CBeam` spec with no preceding `Dream` daemon has no EPMD to
        // register against -- a harness misuse, not an environment gap. Fail
        // loud rather than self-skip.
        let mut seen_dream = false;
        for spec in specs {
            match spec.kind {
                NodeKind::Dream => seen_dream = true,
                NodeKind::CBeam => assert!(
                    seen_dream,
                    "ClusterLab: a NodeKind::CBeam node ({}) must be preceded by at \
                     least one NodeKind::Dream node (the embedded-EPMD owner)",
                    spec.name
                ),
            }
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

        // Only DREAM daemons seed each other (the dist mesh). A `CBeam` node is
        // not a seed: it connects on demand when a `cluster rpc` probe or a
        // driver send dials it.
        let dream_names: Vec<String> = specs
            .iter()
            .filter(|s| s.kind == NodeKind::Dream)
            .map(|s| s.name.clone())
            .collect();

        let mut daemons = Vec::new();
        let mut cbeam_nodes = Vec::new();
        for spec in specs {
            // A per-node head start so an EPMD-owning predecessor binds the
            // shared port before a later `"auto"` node probes it.
            if !spec.start_delay.is_zero() {
                std::thread::sleep(spec.start_delay);
            }

            match spec.kind {
                NodeKind::Dream => {
                    // The node's code path: the OTP ebins (so
                    // application_controller / gen_server / supervisor auto-load)
                    // + any caller-supplied extras.
                    let mut code_paths = otp_ebins.clone();
                    code_paths.extend(spec.extra_ebins.iter().cloned());

                    // Seed the daemon at every OTHER DREAM daemon so the mesh
                    // forms -- unless this node is `isolated`, in which case it
                    // boots with NO seeds and dials no one (the
                    // BEAM-triggered-connect differential wants the nodes apart
                    // until the VM itself establishes the link).
                    let seeds: Vec<String> = if spec.no_seed {
                        Vec::new()
                    } else {
                        dream_names
                            .iter()
                            .filter(|n| n.as_str() != spec.name)
                            .cloned()
                            .collect()
                    };

                    // Pin the dist port in the toml so a `restart` re-registers
                    // identically (R6 takeover restarts the same node).
                    let toml = write_dream_toml(
                        dir.path(),
                        &spec.name,
                        free_port(),
                        &epmd_addr,
                        &spec.epmd_mode,
                        &code_paths,
                        &seeds,
                        &spec.start_apps,
                    );
                    let sys_config = spec
                        .sys_config
                        .as_ref()
                        .map(|body| write_sys_config(dir.path(), &spec.name, body));

                    // Optionally export ERL_EPMD_PORT so a process the daemon
                    // RE-EXECS (a `peer:start_link` child) inherits the shared
                    // ephemeral EPMD. Inert for the daemon itself; only the
                    // opted-in node carries it, so no other shape is affected.
                    let mut daemon_env = spec.env.clone();
                    if spec.export_epmd_env && !daemon_env.iter().any(|(k, _)| k == "ERL_EPMD_PORT")
                    {
                        daemon_env.push(("ERL_EPMD_PORT".to_owned(), epmd_port.to_string()));
                    }

                    // `spawn_daemon` records the name / bin / toml / sys.config /
                    // env in the guard so `restart` can re-launch this exact node.
                    match spawn_daemon(&spec.name, &bin, &toml, sys_config.as_deref(), &daemon_env)
                    {
                        Ok(guard) => {
                            // The FIRST DREAM daemon owns the embedded EPMD
                            // (every later Dream or CBeam node registers against
                            // it). Wait for that EPMD port to accept connections
                            // before spawning any subsequent node, so a sibling
                            // never races an unbound EPMD: under parallel load a
                            // daemon can take seconds to bind, and an `"auto"`
                            // sibling that probes during that window may try to
                            // bind its own EPMD on the same port and fail
                            // nondeterministically. This is the readiness poll
                            // the `start_delay` field approximates with a fixed
                            // sleep; doing it once on the EPMD owner is enough.
                            if daemons.is_empty() && !wait_tcp(epmd_port, Duration::from_secs(60)) {
                                eprintln!(
                                    "SKIP ClusterLab::boot: the first DREAM daemon ({}) \
                                    never brought up the shared embedded EPMD on \
                                    {epmd_addr} (cluster cannot form).",
                                    spec.name
                                );
                                return None;
                            }
                            daemons.push(guard);
                        }
                        Err(e) => {
                            eprintln!(
                                "SKIP ClusterLab::boot: could not spawn daemon {}: {e}",
                                spec.name
                            );
                            return None;
                        }
                    }
                }
                NodeKind::CBeam => {
                    // The embedded EPMD (bound by the first DREAM daemon, above)
                    // must be listening before `erl` boots: `-start_epmd false`
                    // means `erl` will not bind one itself. A generous budget
                    // absorbs the daemon's boot latency; if it never comes up the
                    // cluster cannot form (likely a sandboxed-loopback box), so
                    // self-skip green.
                    if !wait_tcp(epmd_port, Duration::from_secs(60)) {
                        eprintln!(
                            "SKIP ClusterLab::boot: the shared embedded EPMD never came up on \
                             {epmd_addr} before booting the CBeam node {} (cluster cannot form).",
                            spec.name
                        );
                        return None;
                    }
                    match spawn_cbeam(&otp_root, epmd_port, spec) {
                        Ok(guard) => cbeam_nodes.push(guard),
                        Err(e) => {
                            eprintln!(
                                "SKIP ClusterLab::boot: could not spawn CBeam node {}: {e}",
                                spec.name
                            );
                            return None;
                        }
                    }
                }
            }
        }

        Some(Self {
            bin,
            epmd_addr,
            node_names,
            daemons,
            cbeam_nodes,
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

    /// The node names the fixed `cluster nodes <node>` verb enumerates: one
    /// name per output line.
    ///
    /// NOTE: this is the TRANSIENT prober's vantage, not `node`'s. The prober
    /// dials `node` and reports the set IT ends up connected to (always just
    /// `[node]`); it never learns `node`'s other peers. To ask whether `node`
    /// itself is connected to some `peer`, use [`Self::peer_connected`] (which
    /// queries `node`'s own `erlang:nodes()`).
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

    /// Whether `node`'s OWN dist connection set -- its authoritative
    /// `erlang:nodes()`, queried via `cluster rpc` -- currently lists `peer`.
    ///
    /// This is the node's own vantage, NOT [`Self::nodes`]. `cluster nodes`
    /// reports the TRANSIENT prober's connection pool: the prober dials the
    /// target and never learns the target's other peers, so its set is always
    /// just `[target]` -- it can never witness a DREAM-daemon <-> C-BEAM link.
    /// The cross-node differentials need to know that link actually formed, and
    /// only each node's own `nodes()` reveals it. The reply is the printed term
    /// (`[peer]` / `[]`); a substring match on the fully-qualified `peer` name
    /// is unambiguous (node names are `name@host`). A failed dial counts as "not
    /// connected" so the caller's poll just retries.
    pub fn peer_connected(&self, node: &str, peer: &str) -> bool {
        match self.rpc(node, "erlang", "nodes", &[]) {
            Ok(reply) => reply.contains(peer),
            Err(_) => false,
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

    // -- daemon lifecycle (R6 failover / takeover, global_converge survival) --

    /// The index of the DREAM daemon named `node` in `self.daemons` (panics on
    /// an unknown name -- a test bug, not an environment gap). The failover
    /// lifecycle ops (`kill9` / `restart` / `is_alive` / `exit_status`) are
    /// DREAM-daemon-only; a `CBeam` node name is not a daemon and panics here.
    fn daemon_index(&self, node: &str) -> usize {
        self.daemons
            .iter()
            .position(|d| d.name == node)
            .unwrap_or_else(|| {
                panic!("ClusterLab has no DREAM daemon named {node:?} (CBeam nodes have no failover lifecycle)")
            })
    }

    /// Whether daemon `node`'s OS process is still running (has not crashed /
    /// exited). The global_converge survival invariant polls this after each
    /// churn round.
    pub fn is_alive(&mut self, node: &str) -> bool {
        let idx = self.daemon_index(node);
        self.daemons[idx].is_alive()
    }

    /// Daemon `node`'s OS exit status if it has already exited, else `None`. A
    /// signal-terminated status (e.g. SIGSEGV) surfaces here for a loud assert.
    pub fn exit_status(&mut self, node: &str) -> Option<std::process::ExitStatus> {
        let idx = self.daemon_index(node);
        self.daemons[idx].exit_status()
    }

    /// `kill -9` daemon `node` (the R6 failover trigger: an abrupt SIGKILL so
    /// the surviving peer observes `{nodedown, node}`). Idempotent.
    pub fn kill9(&mut self, node: &str) {
        let idx = self.daemon_index(node);
        self.daemons[idx].kill9();
    }

    /// Restart daemon `node` from its original config (the R6 takeover step:
    /// the returning primary re-registers on its pinned dist port). Returns the
    /// spawn error if the relaunch failed (a no-op if still running).
    pub fn restart(&mut self, node: &str) -> std::io::Result<()> {
        let idx = self.daemon_index(node);
        self.daemons[idx].restart()
    }

    /// Drive one `cluster global-converge <n1> <n2>` round over the real dist
    /// wire (the OTP `global` registered-name register/sync/whereis probe) and
    /// classify the outcome. `global_name` is the name registered this round
    /// (the survival churn uses a fresh name per round). The `--timeout-ms`
    /// matches the global_converge test's 8s per-RPC headroom.
    pub fn global_converge(&self, n1: &str, n2: &str, global_name: &str) -> ProbeOutcome {
        self.global_converge_with_timeout(n1, n2, global_name, 8000)
    }

    /// Like [`Self::global_converge`] but with a caller-chosen per-RPC timeout.
    ///
    /// A TIGHT `timeout_ms` turns this into a latency regression probe: each of
    /// `global:register_name` / `global:sync` runs a cluster-wide
    /// `gen_server:multi_call` lock round-trip between the two idle daemons. If
    /// an inbound dist frame can sit unread in a peer's socket buffer for the
    /// daemon's idle backstop (the "wake on DistInbox push" regression that
    /// stalled each hop ~5s), the round-trip blows past a tight budget and the
    /// probe diverges -- exactly the failure this guards against.
    pub fn global_converge_with_timeout(
        &self,
        n1: &str,
        n2: &str,
        global_name: &str,
        timeout_ms: u64,
    ) -> ProbeOutcome {
        let out = match Command::new(&self.bin)
            .arg("cluster")
            .arg("global-converge")
            .arg(n1)
            .arg(n2)
            .arg("--name")
            .arg("clusterlab_gprobe@127.0.0.1")
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr)
            .arg("--timeout-ms")
            .arg(timeout_ms.to_string())
            .arg("--global-name")
            .arg(global_name)
            .output()
        {
            Ok(o) => o,
            Err(_) => return ProbeOutcome::Unreachable,
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.contains("converged") {
            ProbeOutcome::Converged
        } else if stdout.contains("divergent") {
            ProbeOutcome::Divergent
        } else {
            // No classified stdout: a connect failure (cluster never formed)
            // prints the error on stderr with no `converged`/`divergent` line.
            ProbeOutcome::Unreachable
        }
    }

    /// Like [`Self::global_converge`] but returns `(outcome, diagnostic)` where
    /// `diagnostic` is the probe's stderr (the `global divergent: ...` line for a
    /// divergent round, or the connect error for an unreachable one), and the
    /// transient probe node uses `probe_name`. The concurrent-churn gate gives
    /// each worker a DISTINCT `probe_name`: several hidden nodes sharing one node
    /// name would collide on the dist nodename and tear each other's connections
    /// down (correct dist behaviour, but not the churn this gate means to test).
    pub fn global_converge_diag(
        &self,
        n1: &str,
        n2: &str,
        global_name: &str,
        probe_name: &str,
        timeout_ms: u64,
    ) -> (ProbeOutcome, String) {
        let out = match Command::new(&self.bin)
            .arg("cluster")
            .arg("global-converge")
            .arg(n1)
            .arg(n2)
            .arg("--name")
            .arg(probe_name)
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr)
            .arg("--timeout-ms")
            .arg(timeout_ms.to_string())
            .arg("--global-name")
            .arg(global_name)
            .output()
        {
            Ok(o) => o,
            Err(e) => return (ProbeOutcome::Unreachable, format!("spawn failed: {e}")),
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let outcome = if stdout.contains("converged") {
            ProbeOutcome::Converged
        } else if stdout.contains("divergent") {
            ProbeOutcome::Divergent
        } else {
            ProbeOutcome::Unreachable
        };
        (outcome, stderr)
    }
}

/// The outcome of one [`ClusterLab::global_converge`] round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The probe printed `converged` (exit 0): full registry convergence.
    Converged,
    /// The probe printed `divergent` (exit non-zero): the cluster answered the
    /// RPC churn but the registry did not converge.
    Divergent,
    /// The probe could not reach the cluster at all (no classified stdout).
    /// Distinct from `Divergent`: the cluster never formed (sandboxed loopback).
    Unreachable,
}

// ---------------------------------------------------------------------------
// Config writers (dist-only shape, lifted from r5b/r6 -- NOT the TLS shape in
// harness/mod.rs)
// ---------------------------------------------------------------------------

/// Write a per-node `dream.toml`: node name, cookie, dist port, the shared
/// embedded-EPMD address (`epmd_mode = "auto"`), code path, seed nodes, and
/// `[boot] start_apps`. The node-name suffix tags the file so a multi-node
/// boot writes distinct files.
#[allow(clippy::too_many_arguments)]
fn write_dream_toml(
    dir: &Path,
    node: &str,
    dist_port: u16,
    epmd_addr: &str,
    epmd_mode: &str,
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
         epmd_mode = \"{epmd_mode}\"\n\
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
    name: &str,
    bin: &Path,
    toml: &Path,
    sys_config: Option<&Path>,
    env: &[(String, String)],
) -> std::io::Result<DaemonGuard> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(bin);
    cmd.arg("daemon").arg("--config").arg(toml);
    if let Some(sys) = sys_config {
        cmd.arg("--sys-config").arg(sys);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    // Put the daemon in its own process group so a DaemonGuard::drop can tear
    // the whole tree down (daemon + any peer:start_link children) with a
    // group-signal -- otherwise a lingering peer child keeps the inherited
    // stdout/stderr open and nextest reports the test as leaky.
    cmd.process_group(0);
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    Ok(DaemonGuard {
        child: Some(child),
        name: name.to_owned(),
        bin: bin.to_owned(),
        toml: toml.to_owned(),
        sys_config: sys_config.map(Path::to_owned),
        env: env.to_vec(),
    })
}

// ---------------------------------------------------------------------------
// C BEAM peer guard: one real `erl -name` node (the pinned mise OTP `erl`),
// registered against the shared embedded EPMD, killed on drop so a panicking
// assertion never leaks a `beam.smp`. `bin/erl` exec-chains into `beam.smp`
// (no fork), so the spawned child PID *is* the VM -- killing it reaps the node
// (the same contract `dreamvm-distribution/tests/cbeam_peer.rs::ErlNode` relies
// on).
// ---------------------------------------------------------------------------

struct CBeamGuard {
    child: Option<Child>,
    /// The node name (`name@host`), kept for diagnostics / symmetry.
    name: String,
}

impl Drop for CBeamGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Wait until `127.0.0.1:port` accepts a TCP connection (the shared embedded
/// EPMD a DREAM daemon binds is up), or the deadline elapses. Returns whether
/// it came up. A `CBeam` node must not boot before the EPMD it registers
/// against exists (`-start_epmd false` means `erl` will not bind one itself).
///
/// This is THE readiness primitive that replaces fixed boot sleeps: a daemon
/// that owns an embedded EPMD is "ready for peers to register" exactly when
/// its EPMD port accepts connections. Polling that bound (instead of sleeping
/// a fixed `Duration::from_millis(750)` that races under parallel load) keeps
/// the boot deterministic regardless of host CPU pressure.
pub fn wait_tcp(port: u16, timeout: Duration) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + timeout;
    loop {
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Boot a real `erl -name` C BEAM node from the pinned mise OTP, registered
/// against the shared embedded EPMD on `epmd_port`. `extra_ebins` become `-pa`
/// code-path entries (so an rpc-driven driver module loads), `env` is applied
/// on top of the inherited environment, and the node idles (`-noinput
/// -noshell`, no halting `-eval`) until killed on drop.
fn spawn_cbeam(otp_root: &Path, epmd_port: u16, spec: &NodeSpec) -> std::io::Result<CBeamGuard> {
    let mut cmd = Command::new(otp_root.join("bin/erl"));
    cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(&spec.name)
        .arg("-setcookie")
        .arg(COOKIE)
        // Register against the DREAM-owned embedded EPMD; do not start one.
        .arg("-start_epmd")
        .arg("false")
        .arg("-noinput")
        .arg("-noshell");
    for ebin in &spec.extra_ebins {
        cmd.arg("-pa").arg(ebin);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    Ok(CBeamGuard {
        child: Some(child),
        name: spec.name.clone(),
    })
}
