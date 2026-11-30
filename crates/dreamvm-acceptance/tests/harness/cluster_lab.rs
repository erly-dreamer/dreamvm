//! Local cluster harness for distribution acceptance tests.
//!
//! Nodes share one embedded EPMD on an ephemeral port and can be driven through
//! `dreamvm cluster rpc` over real distribution sockets.
//!
//! # Node kinds
//!
//! - [`NodeKind::Dream`]: a real `dreamvm daemon` OS process (the default;
//!   two or more form the DREAM-DREAM mesh).
//! - [`NodeKind::CBeam`]: a real `erl -name` C BEAM node from the selected OTP,
//!   booted alongside the DREAM daemons and registered against the same shared
//!   embedded EPMD. This is the ADR-0008 differential-oracle peer: a
//!   test drives the same RPC against a DREAM daemon and a genuine C BEAM node
//!   and asserts they agree (see `cross_node_alias_demonitor_diff.rs`). A
//!   `CBeam` spec must follow at least one `Dream` spec (the EPMD owner).
//!
//! # Failure and skip convention
//!
//! [`ClusterLab::boot`] returns `None` (the caller self-skips, printing why)
//! only when OTP is unavailable, and that follows the acceptance prerequisite
//! policy, so a strict run fails instead of skipping. A missing `dreamvm`
//! binary, a node that never answers `cluster ping`, or a mesh that never forms
//! is DREAM behaviour under test and fails the test in every run.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::Write as _;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dreamvm_acceptance::port::TcpPortReservation;

use super::{otp_executable, require_otp};

/// The shared cluster cookie every ClusterLab daemon + the probes use.
pub const COOKIE: &str = "clusterlabcookie";

fn transient_probe_name() -> String {
    static NEXT_PROBE: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
    format!(
        "clusterlab_probe_{}_{}@127.0.0.1",
        std::process::id(),
        sequence
    )
}

// ---------------------------------------------------------------------------
// Toolchain and binary discovery
// ---------------------------------------------------------------------------

/// Wall-clock bound on one `cluster rpc` child: its own request timeout starts
/// only after it has connected, so the child needs a parent bound as well.
const RPC_BUDGET: Duration = Duration::from_secs(60);

/// Why a `cluster rpc` child returned no reply.
#[derive(Debug)]
pub enum RpcFailure {
    /// The prober could not connect to the node: it failed before issuing the call,
    /// so retrying with a fresh prober cannot repeat an effect.
    Dial(String),
    /// The prober outlived its bound. The call may or may not have run.
    TimedOut(String),
    /// The call, its arguments or the prober's output failed.
    Call(String),
}

impl std::fmt::Display for RpcFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Dial(e) | Self::TimedOut(e) | Self::Call(e)) = self;
        f.write_str(e)
    }
}

/// Wall-clock bound on one fixture compile.
const COMPILE_BUDGET: Duration = Duration::from_secs(45);

/// Compile an `.erl` source fixture with the selected OTP's `erlc` into `out_ebin`,
/// returning the ebin dir, or `None` (the caller self-skips) when the OTP
/// toolchain itself is absent. Lets a test materialise a driver module onto the
/// nodes' code path from committed `.erl` source rather than committed `.beam`
/// bytes -- the pinned `erlc` is required to run the test anyway, and `.erl`
/// source reads better in review than an opaque binary.
///
/// # Panics
///
/// Panics when the compiler cannot be launched, outlives its bound, exits
/// nonzero or produces no `.beam`: with a toolchain selected, that is a fixture
/// or environment failure, not a missing prerequisite.
pub fn compile_fixture(src: &Path, out_ebin: &Path) -> Option<PathBuf> {
    let otp = require_otp("compile_fixture")?;
    let erlc = otp_executable(&otp, "erlc");
    std::fs::create_dir_all(out_ebin).expect("create fixture ebin dir");
    let out = dreamvm_test::toolchain::output_bounded(
        Command::new(&erlc).arg("-o").arg(out_ebin).arg(src),
        COMPILE_BUDGET,
    );
    assert!(
        out.status.success(),
        "compile_fixture: erlc {} exited {:?}\n{}{}",
        src.display(),
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let beam = out_ebin.join(
        src.with_extension("beam")
            .file_name()
            .expect("fixture name"),
    );
    assert!(
        beam.is_file(),
        "compile_fixture: erlc produced no {}",
        beam.display()
    );
    Some(out_ebin.to_owned())
}

pub use super::dream_cli_bin;

// ---------------------------------------------------------------------------
// Throwaway temp dir (per-node dreamvm.toml / sys.config), removed on drop.
// ---------------------------------------------------------------------------

struct TempDir(tempfile::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("cl-{tag}-"))
            .tempdir()
            .expect("create cluster_lab temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}

// ---------------------------------------------------------------------------
// Daemon guard: one running `dreamvm daemon`, terminated and reaped on drop.
// It retains its launch configuration so restart preserves node identity and
// the fixed distribution port.
// ---------------------------------------------------------------------------

struct DaemonGuard {
    child: Option<Child>,
    /// The node name (`name@host`), so the lab can find this guard by name
    /// for the failover lifecycle ops (`kill9` / `restart` / `is_alive`).
    name: String,
    /// The `dreamvm` binary, kept so a restart re-spawns the same way.
    bin: PathBuf,
    /// The node's `dreamvm.toml` path (the dist port is pinned in it).
    toml: PathBuf,
    /// The node's optional `sys.config` path (passed via `--sys-config`).
    sys_config: Option<PathBuf>,
    /// Extra environment variables to re-apply on a `restart` so the relaunched
    /// node sees the same scratch-dir pointers as the original spawn.
    env: Vec<(String, String)>,
    /// The daemon's one-shot boot notification remains bound across restarts.
    ready_socket: UnixDatagram,
}

impl DaemonGuard {
    /// Whether the daemon child is still running (has not crashed / exited).
    /// `false` once it has exited or been killed.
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

    /// Kill the daemon and everything in its process group without orderly
    /// shutdown so peers observe a dropped distribution connection. Idempotent:
    /// a second call is a no-op.
    fn kill9(&mut self) {
        if let Some(child) = self.child.take() {
            retire_group(child, Duration::ZERO);
        }
    }

    /// Re-spawn the daemon from its original configuration and fixed
    /// distribution port. A no-op while the daemon is running; a daemon that
    /// has exited is reaped first. This starts the child; callers that need
    /// post-boot readiness must observe it separately.
    fn restart(&mut self) -> std::io::Result<()> {
        if self.is_alive() {
            return Ok(());
        }
        if let Some(exited) = self.child.take() {
            // Reap the completed child and clear anything left in its group.
            retire_group(exited, Duration::ZERO);
        }
        let mut guard = spawn_daemon(
            &self.name,
            &self.bin,
            &self.toml,
            self.sys_config.as_deref(),
            &self.env,
            self.ready_socket.try_clone()?,
        )?;
        // Move the freshly spawned child out of the temporary guard (which then
        // drops without a process to tear down) and adopt it.
        self.child = guard.child.take();
        Ok(())
    }
}

/// Tear down a daemon's whole process group and reap the daemon.
///
/// The daemon may have spawned its own children that we want torn down with it
/// (e.g. a `peer:start_link` re-execs the dream binary as a peer child).
/// Killing only the daemon's PID leaves that peer child orphaned and still
/// holding the inherited stdout/stderr, which nextest surfaces as a leak. The
/// daemon was spawned in its own process group (`process_group(0)` in
/// `spawn_daemon`); signal the NEGATIVE pid. `grace` is how long the group may
/// take to exit after SIGTERM before SIGKILL.
fn retire_group(mut child: Child, grace: Duration) {
    let pgid = child.id() as i32;
    if !grace.is_zero() {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(format!("-{pgid}"))
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + grace;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
    }
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{pgid}"))
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            retire_group(child, Duration::from_millis(800));
        }
    }
}

// ---------------------------------------------------------------------------
// Node specification
// ---------------------------------------------------------------------------

/// Which kind of node to boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A real `dreamvm daemon` OS process.
    Dream,
    /// A real `erl -name` C BEAM node from the selected OTP installation,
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
    /// The node implementation to launch.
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
    /// shared EPMD, else bind it. `"embedded"`: own the embedded EPMD. Pin
    /// ownership to a node that remains alive when a scenario kills a peer.
    pub epmd_mode: String,
    /// A delay to wait BEFORE spawning this node, relative to the previous
    /// node's spawn. Lets a caller give the EPMD-owning node a head start so it
    /// binds the shared port before a later `"auto"` node probes it.
    /// `Duration::ZERO` boots nodes back-to-back.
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

    /// Pin embedded EPMD ownership to this node.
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
/// the temp dir, so the `dreamvm.toml` / `sys.config` files outlive the daemons'
/// whole life. The embedded EPMD lives inside the first daemon (`epmd_mode =
/// "auto"`), so dropping the daemons drops the EPMD -- there is no separate
/// EPMD process to tear down for the DREAM-DREAM shape.
pub struct ClusterLab {
    /// The `dreamvm` binary all probes shell out to.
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
    /// Boot the cluster from `specs`. Returns `None` (the caller self-skips)
    /// only when OTP is absent, under the acceptance prerequisite policy, which
    /// fails a strict run. A missing `dreamvm` binary or a launched node's
    /// startup failure is a test failure.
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
    /// port before launching each `erl` node and fails with diagnostics if it
    /// never comes up within the shared boot deadline.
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

        let otp = require_otp("ClusterLab::boot")?;
        let bin = dream_cli_bin();

        let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));
        let erl = specs
            .iter()
            .any(|spec| spec.kind == NodeKind::CBeam)
            .then(|| otp_executable(&otp, "erl"));
        let dir = TempDir::new("boot");

        // Hold every startup port while the cluster configuration is assembled.
        // Bind-and-drop selection can hand two not-yet-listening daemons the
        // same port. Releasing one reservation per launch, then waiting for that
        // daemon to take ownership, removes that race without retry sleeps.
        let mut epmd_reservation =
            Some(TcpPortReservation::reserve().expect("reserve the shared embedded-EPMD port"));
        let epmd_port = epmd_reservation
            .as_ref()
            .expect("EPMD reservation is present before the first daemon")
            .port();
        let epmd_addr = format!("127.0.0.1:{epmd_port}");
        let mut dist_reservations = specs
            .iter()
            .filter(|spec| spec.kind == NodeKind::Dream)
            .map(|_| TcpPortReservation::reserve().expect("reserve a DREAM distribution port"))
            .collect::<VecDeque<_>>();

        let node_names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();

        // Only DREAM daemons seed each other (the dist mesh). A `CBeam` node is
        // not a seed: it connects on demand when a `cluster rpc` probe or a
        // driver send dials it.
        let dream_names: Vec<String> = specs
            .iter()
            .filter(|s| s.kind == NodeKind::Dream)
            .map(|s| s.name.clone())
            .collect();

        // Use the existing 60-second TCP startup bound as one cluster boot
        // deadline, also covering the final READY=1 notifications.
        let boot_deadline = Instant::now() + Duration::from_secs(60);
        let mut daemons = Vec::new();
        let mut cbeam_nodes = Vec::new();
        for spec in specs {
            // A per-node head start so an EPMD-owning predecessor binds the
            // shared port before a later `"auto"` node probes it.
            let remaining = boot_deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "ClusterLab::boot: the boot deadline expired before launching {}",
                spec.name
            );
            if !spec.start_delay.is_zero() {
                std::thread::sleep(spec.start_delay.min(remaining));
                assert!(
                    Instant::now() < boot_deadline,
                    "ClusterLab::boot: the boot deadline expired during the start delay \
                     before {}",
                    spec.name
                );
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

                    // Pin the distribution port so restart preserves the same
                    // externally observable listener address.
                    let dist_reservation = dist_reservations
                        .pop_front()
                        .expect("every DREAM spec has a port reservation");
                    let dist_port = dist_reservation.port();
                    // The first DREAM daemon hosts the shared EPMD itself. In `auto` mode
                    // it would borrow any listener that took the port after its
                    // reservation was released; `embedded` fails instead.
                    let epmd_mode = if daemons.is_empty() {
                        "embedded"
                    } else {
                        spec.epmd_mode.as_str()
                    };
                    let toml = write_dream_toml(
                        dir.path(),
                        &spec.name,
                        dist_port,
                        &epmd_addr,
                        epmd_mode,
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

                    // The distribution listener comes up before OTP kernel's
                    // `rex` child. Give this daemon its own systemd-compatible
                    // READY socket so the lab admits RPC only after boot's
                    // existing final readiness publication. Keep it bound in
                    // the guard so a later daemon restart can still notify.
                    assert!(
                        !daemon_env.iter().any(|(key, _)| key == "NOTIFY_SOCKET"),
                        "ClusterLab owns each DREAM daemon's NOTIFY_SOCKET"
                    );
                    let ready_path = dir.path().join(format!("ready-{}.sock", daemons.len()));
                    let ready_socket = UnixDatagram::bind(&ready_path).unwrap_or_else(|error| {
                        panic!(
                            "ClusterLab::boot: cannot bind readiness socket for {}: {error}",
                            spec.name
                        )
                    });
                    ready_socket.set_nonblocking(true).unwrap_or_else(|error| {
                        panic!(
                            "ClusterLab::boot: cannot poll readiness socket for {}: {error}",
                            spec.name
                        )
                    });
                    daemon_env.push((
                        "NOTIFY_SOCKET".to_owned(),
                        ready_path.to_string_lossy().into_owned(),
                    ));

                    // `spawn_daemon` records the name / bin / toml / sys.config /
                    // env in the guard so `restart` can re-launch this exact node.
                    // Release only this daemon's port (and, for the owner, the
                    // EPMD port) immediately before spawn. Future daemon ports
                    // remain bound by the harness until their turn.
                    assert!(
                        Instant::now() < boot_deadline,
                        "ClusterLab::boot: the boot deadline expired before spawning {}",
                        spec.name
                    );
                    if daemons.is_empty() {
                        epmd_reservation
                            .take()
                            .expect("the first DREAM daemon owns EPMD")
                            .release();
                    }
                    dist_reservation.release();
                    match spawn_daemon(
                        &spec.name,
                        &bin,
                        &toml,
                        sys_config.as_deref(),
                        &daemon_env,
                        ready_socket,
                    ) {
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
                            if daemons.is_empty()
                                && !wait_tcp(
                                    epmd_port,
                                    boot_deadline.saturating_duration_since(Instant::now()),
                                )
                            {
                                panic!(
                                    "ClusterLab::boot: the first DREAM daemon ({}) never bound \
                                     shared EPMD at {epmd_addr} before the boot deadline",
                                    spec.name
                                );
                            }
                            if !wait_tcp(
                                dist_port,
                                boot_deadline.saturating_duration_since(Instant::now()),
                            ) {
                                panic!(
                                    "ClusterLab::boot: DREAM daemon {} never bound distribution \
                                     port {dist_port} before the boot deadline",
                                    spec.name
                                );
                            }
                            daemons.push(guard);
                        }
                        Err(error) => panic!(
                            "ClusterLab::boot: could not spawn daemon {}: {error}",
                            spec.name
                        ),
                    }
                }
                NodeKind::CBeam => {
                    // The embedded EPMD (bound by the first DREAM daemon, above)
                    // must be listening before `erl` boots: `-start_epmd false`
                    // means `erl` will not bind one itself. A generous budget
                    // absorbs the daemon's boot latency; if it never comes up the
                    // cluster cannot form (likely a sandboxed-loopback box), so
                    // self-skip green.
                    if !wait_tcp(
                        epmd_port,
                        boot_deadline.saturating_duration_since(Instant::now()),
                    ) {
                        panic!(
                            "ClusterLab::boot: shared EPMD at {epmd_addr} was unavailable \
                             before booting CBeam node {}",
                            spec.name
                        );
                    }
                    assert!(
                        Instant::now() < boot_deadline,
                        "ClusterLab::boot: the boot deadline expired before spawning {}",
                        spec.name
                    );
                    match spawn_cbeam(
                        erl.as_deref().expect("CBeam nodes require erl"),
                        epmd_port,
                        spec,
                    ) {
                        Ok(guard) => cbeam_nodes.push(guard),
                        Err(error) => panic!(
                            "ClusterLab::boot: could not spawn CBeam node {}: {error}",
                            spec.name
                        ),
                    }
                }
            }
        }

        // Launch every peer before waiting: a sync_nodes boot may need a
        // sibling daemon to join before either node can publish READY=1.
        // The same boot deadline covers every READY notice.
        let mut ready = vec![false; daemons.len()];
        while ready.iter().any(|state| !*state) {
            for (guard, state) in daemons.iter_mut().zip(&mut ready) {
                if *state {
                    continue;
                }
                match guard
                    .child
                    .as_mut()
                    .expect("launched daemon has a child")
                    .try_wait()
                {
                    Ok(Some(status)) => {
                        panic!(
                            "ClusterLab::boot: DREAM daemon {} exited before READY=1: {status}",
                            guard.name
                        );
                    }
                    Err(error) => {
                        panic!(
                            "ClusterLab::boot: cannot inspect DREAM daemon {}: {error}",
                            guard.name
                        );
                    }
                    Ok(None) => {}
                }
                let mut notice = [0u8; 64];
                match guard.ready_socket.recv(&mut notice) {
                    Ok(length) if &notice[..length] == b"READY=1\n" => *state = true,
                    Ok(length) => {
                        panic!(
                            "ClusterLab::boot: DREAM daemon {} sent unexpected readiness notice {:?}",
                            guard.name,
                            &notice[..length]
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        panic!(
                            "ClusterLab::boot: cannot read readiness for {}: {error}",
                            guard.name
                        );
                    }
                }
            }
            if ready.iter().all(|state| *state) {
                break;
            }
            if Instant::now() >= boot_deadline {
                let pending = daemons
                    .iter()
                    .zip(&ready)
                    .filter_map(|(guard, state)| (!*state).then_some(guard.name.as_str()))
                    .collect::<Vec<_>>();
                panic!(
                    "ClusterLab::boot: DREAM daemons did not publish READY=1 before the boot deadline: {pending:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            Instant::now() < boot_deadline,
            "ClusterLab::boot: READY=1 arrived after the boot deadline"
        );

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
    /// wire (via the `dreamvm cluster rpc` control plane) and return the
    /// reply term's printed form.
    ///
    /// `args` are SIMPLE term tokens (atoms / base-10 integers / `"strings"`);
    /// the verb parses them. Returns `Err` on a failed dial / non-zero exit and
    /// when the CLI child outlives its bound.
    pub fn rpc(&self, node: &str, m: &str, f: &str, args: &[&str]) -> Result<String, String> {
        self.rpc_within(node, m, f, args, RPC_BUDGET)
    }

    /// [`rpc`](Self::rpc) with an explicit wall-clock bound for the CLI child, so a
    /// polling caller can pass the time left in its own deadline. A child that
    /// outlives `budget` is killed and reported as `Err`.
    pub fn rpc_within(
        &self,
        node: &str,
        m: &str,
        f: &str,
        args: &[&str],
        budget: Duration,
    ) -> Result<String, String> {
        self.rpc_classified(node, m, f, args, budget)
            .map_err(|e| e.to_string())
    }

    /// [`rpc_within`](Self::rpc_within) that keeps apart a prober that could not
    /// reach the node (safe to retry), one that timed out (outcome unknown), and
    /// every other failure.
    pub fn rpc_classified(
        &self,
        node: &str,
        m: &str,
        f: &str,
        args: &[&str],
        budget: Duration,
    ) -> Result<String, RpcFailure> {
        let probe_name = transient_probe_name();
        let mut cmd = Command::new(&self.bin);
        cmd.arg("cluster")
            .arg("rpc")
            .arg(node)
            .arg(m)
            .arg(f)
            .arg("--name")
            .arg(probe_name)
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr);
        for a in args {
            cmd.arg("--arg").arg(a);
        }
        let out = dreamvm_test::toolchain::run_bounded(cmd, budget);
        if out.timed_out {
            return Err(RpcFailure::TimedOut(format!(
                "cluster rpc {m}:{f} on {node} outlived {budget:?}: {}",
                out.stderr.trim()
            )));
        }
        if !out.status.success() {
            let detail = format!(
                "cluster rpc {m}:{f} on {node} exited {:?}: {}",
                out.status.code(),
                out.stderr.trim()
            );
            // The CLI prints this when the dial or handshake fails, before any
            // call is issued; any other nonzero exit is the call or its
            // arguments failing.
            return Err(if out.stderr.contains("could not connect to") {
                RpcFailure::Dial(detail)
            } else {
                RpcFailure::Call(detail)
            });
        }
        let line = out.stdout.trim().to_owned();
        if line.is_empty() {
            return Err(RpcFailure::Call(format!(
                "cluster rpc {m}:{f} on {node} produced no output"
            )));
        }
        Ok(line)
    }

    /// `ping` a node via the fixed `cluster ping` verb. Returns `true` on
    /// `pong`, `false` otherwise (a failed dial is `pang`).
    pub fn ping(&self, node: &str) -> bool {
        self.ping_within(node, RPC_BUDGET)
    }

    /// [`ping`](Self::ping) with an explicit wall-clock bound; a child that
    /// outlives it is killed and counts as `pang`.
    pub fn ping_within(&self, node: &str, budget: Duration) -> bool {
        let mut cmd = Command::new(&self.bin);
        cmd.arg("cluster")
            .arg("ping")
            .arg(node)
            .arg("--name")
            .arg(transient_probe_name())
            .arg("--cookie")
            .arg(COOKIE)
            .arg("--epmd-address")
            .arg(&self.epmd_addr);
        let out = dreamvm_test::toolchain::run_bounded(cmd, budget);
        !out.timed_out && out.stdout.trim() == "pong"
    }

    /// Poll `ping` against `node` until it answers `pong`, or the timeout
    /// passes. Returns whether it came up.
    pub fn await_ping(&self, node: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if self.ping_within(node, left.min(RPC_BUDGET)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Wait until both `n1` and `n2` answer `ping`. Returns `(n1_up, n2_up)`.
    pub fn await_both_up(&self, n1: &str, n2: &str, timeout: Duration) -> (bool, bool) {
        let deadline = Instant::now() + timeout;
        let (mut a, mut b) = (false, false);
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            a = self.ping_within(n1, left.min(RPC_BUDGET));
            let left = deadline.saturating_duration_since(Instant::now());
            b = self.ping_within(n2, left.min(RPC_BUDGET));
            if a && b {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        (a, b)
    }

    /// The port of the lab's shared EPMD.
    pub fn epmd_port(&self) -> u16 {
        self.epmd_addr
            .rsplit(':')
            .next()
            .and_then(|port| port.parse().ok())
            .expect("the lab's EPMD address ends in a port")
    }

    /// `node`'s own `erlang:nodes()` (over `cluster rpc`) as complete node names.
    ///
    /// This is the node's own vantage. `cluster nodes` reports the TRANSIENT
    /// prober's connection pool, which only ever holds the target, so it can
    /// never witness a DREAM-daemon <-> C-BEAM link; only each node's own
    /// `nodes()` does. The reply is the printed list (`['a@h','b@h']` / `[]`),
    /// decoded here so callers compare whole names. `Err` means no view was
    /// obtained (failed dial, timeout, or an unparseable reply), which is never
    /// a statement about connectivity.
    pub fn nodes_within(&self, node: &str, budget: Duration) -> Result<Vec<String>, String> {
        let reply = self.rpc_within(node, "erlang", "nodes", &[], budget)?;
        super::atom_list(&reply).map_err(|e| format!("erlang:nodes() on {node}: {e}"))
    }

    /// Poll `node`'s `erlang:nodes()` until it lists exactly `peer`, or the
    /// timeout passes. Returns the last view obtained, or the last error when
    /// none was.
    pub fn await_nodes_contains(
        &self,
        node: &str,
        peer: &str,
        timeout: Duration,
    ) -> Result<Vec<String>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline
                .saturating_duration_since(Instant::now())
                .min(RPC_BUDGET);
            let view = self.nodes_within(node, left);
            if view.as_ref().is_ok_and(|v| v.iter().any(|n| n == peer))
                || Instant::now() >= deadline
            {
                return view;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Whether `node`'s own connection set currently lists `peer` by its
    /// complete name. A failed query counts as "not connected" so a positive
    /// poll just retries; negative polls use [`await_peer_disconnected`], which
    /// needs an obtained view.
    ///
    /// [`await_peer_disconnected`]: Self::await_peer_disconnected
    pub fn peer_connected(&self, node: &str, peer: &str) -> bool {
        self.peer_connected_within(node, peer, RPC_BUDGET)
    }

    fn peer_connected_within(&self, node: &str, peer: &str, budget: Duration) -> bool {
        self.peer_listed_within(node, peer, budget) == Ok(true)
    }

    /// `Ok(listed)` only when a view of `node`'s `nodes()` was obtained.
    fn peer_listed_within(&self, node: &str, peer: &str, budget: Duration) -> Result<bool, String> {
        Ok(self.nodes_within(node, budget)?.iter().any(|n| n == peer))
    }

    /// Poll until both nodes report the other in their live connection set.
    pub fn await_peer_mesh(&self, first: &str, second: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let left = || {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(RPC_BUDGET)
            };
            if self.peer_connected_within(first, second, left())
                && self.peer_connected_within(second, first, left())
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Poll until both nodes, each in an obtained view, report the other
    /// disconnected. A failed query never counts as a disconnect.
    pub fn await_peer_disconnected(&self, first: &str, second: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let left = || {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(RPC_BUDGET)
            };
            if self.peer_listed_within(first, second, left()) == Ok(false)
                && self.peer_listed_within(second, first, left()) == Ok(false)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Disconnect `target` from `from` via `erlang:disconnect_node/1`.
    pub fn disconnect_node(&self, from: &str, target: &str) -> bool {
        match self.rpc(from, "erlang", "disconnect_node", &[target]) {
            Ok(reply) => reply.contains("true"),
            Err(_) => false,
        }
    }

    /// Connect `target` from `from` via `net_kernel:connect_node/1`. Returns `true` on connect.
    pub fn connect_peer(&self, from: &str, target: &str) -> bool {
        match self.rpc(from, "net_kernel", "connect_node", &[target]) {
            Ok(reply) => reply.contains("true"),
            Err(_) => false,
        }
    }

    /// `app-status` of `app` on `node` via the fixed `cluster app-status` verb:
    /// `running` / `loaded` / `absent`, or `None` on a failed dial.
    pub fn app_status(&self, app: &str, node: &str) -> Option<String> {
        let probe_name = transient_probe_name();
        let out = Command::new(&self.bin)
            .arg("cluster")
            .arg("app-status")
            .arg(app)
            .arg(node)
            .arg("--name")
            .arg(probe_name)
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

    // -- daemon lifecycle ---------------------------------------------------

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
    /// exited).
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

    /// Kill daemon `node` without orderly shutdown. Idempotent.
    pub fn kill9(&mut self, node: &str) {
        let idx = self.daemon_index(node);
        self.daemons[idx].kill9();
    }

    /// Restart daemon `node` from its original configuration and pinned
    /// distribution port. A no-op if it is still running.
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
        self.global_converge_diag(
            n1,
            n2,
            global_name,
            "clusterlab_gprobe@127.0.0.1",
            timeout_ms,
        )
        .0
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
// Distribution-only configuration writers
// ---------------------------------------------------------------------------

/// Write a per-node `dreamvm.toml`: node name, cookie, dist port, the shared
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
        "[project]\n\
         code_paths = [{code_list}]\n\
         start_apps = [{app_list}]\n\
         \n\
         [node]\n\
         name = \"{node}\"\n\
         cookie = \"{COOKIE}\"\n\
         port_range = [{dist_port}, {dist_port}]\n\
         epmd = \"{epmd_addr}\"\n\
         epmd_mode = \"{epmd_mode}\"\n\
         seed_nodes = [{seed_list}]\n",
    );
    let mut f = std::fs::File::create(&path).expect("create dreamvm.toml");
    f.write_all(toml.as_bytes()).expect("write dreamvm.toml");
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

/// Spawn one `dreamvm daemon` with the given config, optionally passing a
/// `--sys-config`. Inherits stdout/stderr so a failing daemon's banner/error is
/// visible in the test output (dev tooling: loud is good).
fn spawn_daemon(
    name: &str,
    bin: &Path,
    toml: &Path,
    sys_config: Option<&Path>,
    env: &[(String, String)],
    ready_socket: UnixDatagram,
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
        ready_socket,
    })
}

// ---------------------------------------------------------------------------
// C BEAM peer guard: one real `erl -name` node from the selected OTP,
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
/// A daemon that owns an embedded EPMD is ready for peers once its EPMD port
/// accepts connections. Polling the port avoids fixed sleeps that race under
/// host load.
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

/// Boot a real `erl -name` C BEAM node from the selected OTP, registered
/// against the shared embedded EPMD on `epmd_port`. `extra_ebins` become `-pa`
/// code-path entries (so an rpc-driven driver module loads), `env` is applied
/// on top of the inherited environment, and the node idles (`-noinput
/// -noshell`, no halting `-eval`) until killed on drop.
fn spawn_cbeam(erl: &Path, epmd_port: u16, spec: &NodeSpec) -> std::io::Result<CBeamGuard> {
    let mut cmd = Command::new(erl);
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
