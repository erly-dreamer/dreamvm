//! Live 2-daemon differential for `erlang:disconnect_node/1`'s local
//! `erts_do_net_exits` teardown (DREAM-to-DREAM, real delivery vs C BEAM).
//!
//! # The gap this closes
//!
//! `dist_exit_link_e2e.rs` proves the *natural* nodedown path: when a peer is
//! `kill -9`'d, the node holding a dist link to a pid on it receives
//! `{'EXIT', Target, noconnection}`. What that test does NOT reach is the
//! *explicit* teardown: `erlang:disconnect_node(Node)`. OTP's `disconnect_node`
//! delegates to `net_kernel:disconnect/1`, which brings the connection down and
//! runs `erts_do_net_exits` -- so a linked local process must ALSO receive
//! `{'EXIT', Target, noconnection}`.
//!
//! DREAM's daemon originally serviced the queued `disconnect_node/1` request via
//! a bare `DreamNode::disconnect` (socket close + pool removal) that skipped the
//! `nodedown` fan-out entirely: local links/monitors to the disconnected node
//! were silently leaked and `monitor_nodes` subscribers were never notified.
//! The `DreamNode::disconnect_and_fanout` path (wired into the daemon's
//! `drain_disconnect_requests` loop) fires the same `noconnection` teardown a
//! lost connection would. This test is the live proof.
//!
//! # What it proves (when green)
//!
//! Two real `dreamvm daemon` OS processes (n1, n2) boot as seed peers over
//! an embedded EPMD, each loading the SAME `dist_exit_link_drv` fixture the
//! natural-nodedown differential uses. n1's registered `trap_exit` coordinator
//! links to a fresh pid on n2 (`link_remote/1`). n1 then calls
//! `erlang:disconnect_node('n2@127.0.0.1')`. n1's coordinator must collect
//! `{'EXIT', Target, noconnection}` -- neither node was killed; the connection
//! was torn down by the explicit BIF.
//!
//! # Differential gate (ADR 0008)
//!
//! The observable is definitionally the same `noconnection` link-exit that
//! `erts_do_net_exits` delivers on ANY connection loss, so it reuses the
//! committed C BEAM oracle
//! `crates/dreamvm-test-fixtures/fixtures/dist_exit_link/exit_link.oracle`'s
//! `nodedown` step (`noconnection`). The test asserts DREAM's live
//! disconnect_node observable equals that oracle atom.
//!
//! # Why this is NOT behind `#![cfg(acceptance)]`
//!
//! The test is self-contained: it materializes the committed driver fixture,
//! uses embedded EPMD, and needs no external EPMD daemon. An ordinary workspace
//! run may skip when OTP or the `dreamvm` binary is unavailable, or when the
//! environment blocks loopback distribution.

mod harness;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_acceptance::port::TcpPortReservation;
use erly_erldist_tokio::{ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_rpc_tokio::{AsyncClient, DriveError};
use erly_symbols::{Atom, NodeName};
use harness::cluster_lab::wait_tcp;
use harness::require_otp;

const COOKIE: &str = "discnodecookie";

// ---------------------------------------------------------------------------
// Binary discovery
// ---------------------------------------------------------------------------

fn dream_cli_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DREAM_CLI_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let profile_dir = exe.parent()?.parent()?;
    for name in ["dreamvm", "dreamvm-cli"] {
        let here = profile_dir.join(name);
        if here.is_file() {
            return Some(here);
        }
    }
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

// ---------------------------------------------------------------------------
// Fixture ebin materialisation + per-node config.
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-discnode-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create discnode temp dir");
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

/// Materialise the driver ebin from the committed `.beam` fixture -- the SAME
/// `dist_exit_link_drv` the natural-nodedown differential + its oracle use.
fn build_drv_ebin(dir: &Path) -> PathBuf {
    let ebin = dir.join("drv").join("ebin");
    std::fs::create_dir_all(&ebin).expect("create drv ebin");
    let bytes = dreamvm_test_fixtures::fixture_bytes("dist_exit_link_drv");
    std::fs::write(ebin.join("dist_exit_link_drv.beam"), bytes).expect("write driver .beam");
    ebin
}

fn write_dream_toml(
    dir: &Path,
    node: &str,
    dist_port: u16,
    epmd_addr: &str,
    epmd_mode: &str,
    code_paths: &[PathBuf],
    seed: &str,
) -> PathBuf {
    let idx = if node.starts_with("n1") { 1 } else { 2 };
    let path = dir.join(format!("dream-n{idx}.toml"));
    let code_list = code_paths
        .iter()
        .map(|p| format!("\"{}\"", p.display()))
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
         seed_nodes = [\"{seed}\"]\n\
         \n\
         [code]\n\
         paths = [{code_list}]\n\
         \n\
         [boot]\n\
         start_apps = [\"kernel\"]\n",
    );
    let mut f = std::fs::File::create(&path).expect("create dream.toml");
    f.write_all(toml.as_bytes()).expect("write dream.toml");
    path
}

// ---------------------------------------------------------------------------
// Daemon guard.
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

fn spawn_daemon(bin: &Path, toml: &Path) -> std::io::Result<DaemonGuard> {
    let child = Command::new(bin)
        .arg("daemon")
        .arg("--config")
        .arg(toml)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    Ok(DaemonGuard { child: Some(child) })
}

// ---------------------------------------------------------------------------
// RPC client to a live daemon (pattern from dreamvm-cli::cluster_cmd).
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum RpcError {
    #[error("rpc round-trip timed out for {call}")]
    Timeout { call: &'static str },
    #[error("dist channel went down before {call} completed")]
    NodeDown { call: &'static str },
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone { call: &'static str },
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<DriveError<E>> for RpcError {
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::Timeout { call: label },
            DriveError::NodeDown { label, .. } => Self::NodeDown { call: label },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            // Unreachable: this client only issues run_rpc, never erpc.
            // Same mapping erly's own wrapper clients use for the variant.
            DriveError::SpawnNotNegotiated { label } => Self::DriverGone { call: label },
        }
    }
}

type DaemonClient = AsyncClient<erly_erldist_tokio::DistConnection, RpcError>;

/// Dial a daemon as a transient hidden node and return a live RPC client.
async fn dial(peer: &str, prober: &str, epmd_addr: &str) -> Option<DaemonClient> {
    let local_name = NodeName::parse(prober).ok()?;
    let peer_name = NodeName::parse(peer).ok()?;
    let identity =
        HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, DFlags::default());
    let opts = ConnectOptions {
        epmd_address: epmd_addr.parse().ok()?,
        ..ConnectOptions::default()
    };

    let conn = erly_erldist_tokio::connect(&identity, &peer_name, COOKIE, &opts)
        .await
        .ok()?;
    let creation = conn.local_creation();
    let local_for_rpc = LocalCaller::try_from_raw(conn.local_node_name().clone(), creation)
        .or_else(|| LocalCaller::try_from_raw(conn.local_node_name().clone(), 1))
        .expect("creation = 1 is non-zero");
    let spawn_negotiated = conn.negotiated_flags().contains(DFlag::Spawn);
    let rpc = Rpc::new(local_for_rpc, spawn_negotiated);
    let mut client = AsyncClient::spawn(conn, rpc);
    // `collect_exit/2` parks inside a `receive` for up to its TimeoutMs argument.
    // 30s client timeout leaves generous headroom over that.
    client.set_rpc_timeout(Duration::from_secs(30));
    Some(client)
}

/// Issue one `rpc:call(dist_exit_link_drv, function, args)` and return the reply.
async fn rpc_drv(
    client: &DaemonClient,
    function: &str,
    args: Vec<Term>,
    label: &'static str,
) -> Result<Term, RpcError> {
    rpc_mfa(client, "dist_exit_link_drv", function, args, label).await
}

/// Issue one `rpc:call(module, function, args)` and return the raw reply term.
async fn rpc_mfa(
    client: &DaemonClient,
    module: &str,
    function: &str,
    args: Vec<Term>,
    label: &'static str,
) -> Result<Term, RpcError> {
    let module = Atom::from_utf8(module.as_bytes()).expect("module atom ASCII");
    let function = Atom::from_utf8(function.as_bytes()).expect("function atom ASCII");
    let args = Term::List {
        elements: args,
        tail: Box::new(Term::Nil),
    };
    let env = RpcEnvelope {
        module,
        function,
        args,
        label,
    };
    client.run_rpc(env).await
}

/// Decode a reply atom to its string form.
fn atom_str(term: &Term) -> Option<String> {
    match term {
        Term::Atom(a) => Some(a.as_str().to_owned()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The committed C BEAM oracle (shared with the natural-nodedown differential).
// ---------------------------------------------------------------------------

/// Read `{exit_link_oracle, [{step, Observable}, ...]}` and return the
/// observable atom for a given step.
fn oracle_step(step: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures/dist_exit_link/exit_link.oracle");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read dist_exit_link oracle {}: {e}", path.display()));
    let needle = format!("{{{step},");
    let start = text
        .find(&needle)
        .unwrap_or_else(|| panic!("oracle missing {step} step: {text:?}"));
    let rest = &text[start + needle.len()..];
    rest.trim_start()
        .split(|c: char| c == '}' || c == ',' || c.is_whitespace())
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("oracle {step} observable unparsable: {text:?}"))
        .to_owned()
}

// ---------------------------------------------------------------------------
// Cluster boot + RPC clients.
// ---------------------------------------------------------------------------

const N1: &str = "n1@127.0.0.1";
const N2: &str = "n2@127.0.0.1";

struct Cluster {
    _dir: TempDir,
    _d1: DaemonGuard,
    _d2: DaemonGuard,
    c1: DaemonClient,
    c2: DaemonClient,
    rt: tokio::runtime::Runtime,
}

/// Boot n1 + n2 as seed peers loading the driver, dial both as hidden RPC
/// nodes, and start the coordinator on each. Returns `None` (caller self-skips
/// green) when the toolchain / binary is absent or the cluster never forms.
fn boot_cluster(bin: &Path, otp_ebins: &[PathBuf]) -> Option<Cluster> {
    let dir = TempDir::new("cluster");
    let drv_ebin = build_drv_ebin(dir.path());
    let mut code_paths = otp_ebins.to_vec();
    code_paths.push(drv_ebin);

    let epmd_reservation = TcpPortReservation::reserve().expect("reserve the embedded-EPMD port");
    let n1_reservation = TcpPortReservation::reserve().expect("reserve n1's distribution port");
    let n2_reservation = TcpPortReservation::reserve().expect("reserve n2's distribution port");
    let epmd_port = epmd_reservation.port();
    let n1_port = n1_reservation.port();
    let n2_port = n2_reservation.port();
    let epmd_addr = format!("127.0.0.1:{epmd_port}");

    // n1 (the ACTOR) owns the embedded EPMD; n2 uses it.
    let toml1 = write_dream_toml(
        dir.path(),
        N1,
        n1_port,
        &epmd_addr,
        "embedded",
        &code_paths,
        N2,
    );
    let toml2 = write_dream_toml(dir.path(), N2, n2_port, &epmd_addr, "auto", &code_paths, N1);

    epmd_reservation.release();
    n1_reservation.release();
    let d1 = match spawn_daemon(bin, &toml1) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP dist_disconnect_node_diff: could not spawn n1 daemon: {e}");
            return None;
        }
    };
    if !wait_tcp(epmd_port, Duration::from_secs(60)) {
        eprintln!(
            "SKIP dist_disconnect_node_diff: n1's embedded EPMD on {epmd_addr} never came up."
        );
        return None;
    }
    if !wait_tcp(n1_port, Duration::from_secs(60)) {
        eprintln!(
            "SKIP dist_disconnect_node_diff: n1 never bound its reserved distribution port {n1_port}."
        );
        return None;
    }
    n2_reservation.release();
    let d2 = match spawn_daemon(bin, &toml2) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP dist_disconnect_node_diff: could not spawn n2 daemon: {e}");
            return None;
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let prober1 = format!("discnode_p1_{}@127.0.0.1", std::process::id());
    let prober2 = format!("discnode_p2_{}@127.0.0.1", std::process::id());

    let clients = rt.block_on(async {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let c1 = dial(N1, &prober1, &epmd_addr).await;
            let c2 = dial(N2, &prober2, &epmd_addr).await;
            if let (Some(c1), Some(c2)) = (c1, c2) {
                let s1 = rpc_drv(&c1, "start", vec![], "drv:start/0 (n1)").await;
                let s2 = rpc_drv(&c2, "start", vec![], "drv:start/0 (n2)").await;
                if matches!(&s1, Ok(t) if atom_str(t).as_deref() == Some("ok"))
                    && matches!(&s2, Ok(t) if atom_str(t).as_deref() == Some("ok"))
                {
                    return Some((c1, c2));
                }
            }
            if Instant::now() >= deadline {
                eprintln!(
                    "SKIP dist_disconnect_node_diff: daemons did not form the cluster \
                     within the window (likely a sandboxed-loopback environment)."
                );
                return None;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });

    let (c1, c2) = clients?;
    Some(Cluster {
        _dir: dir,
        _d1: d1,
        _d2: d2,
        c1,
        c2,
        rt,
    })
}

/// Spawn an idle target on n2 and return its pid term.
async fn spawn_target(c2: &DaemonClient, tag: &'static str) -> Term {
    let target = rpc_drv(c2, "spawn_target", vec![], tag)
        .await
        .expect("spawn_target on n2");
    assert!(
        matches!(&target, Term::Pid(_)),
        "spawn_target must return a pid, got {target:?}"
    );
    target
}

// ---------------------------------------------------------------------------
// The live differential.
// ---------------------------------------------------------------------------

/// n1's `trap_exit` coordinator links to a fresh pid on n2, then n1 calls
/// `erlang:disconnect_node('n2@127.0.0.1')`. Neither node is killed: the
/// explicit BIF tears the connection down, and n1's coordinator must collect
/// `{'EXIT', Target, noconnection}` -- matching C BEAM's `erts_do_net_exits`
/// (oracle: the `nodedown` step's `noconnection`).
#[test]
fn disconnect_node_delivers_noconnection_link_exit_matching_c_beam() {
    let Some(otp) = require_otp("dist_disconnect_node_diff") else {
        return;
    };
    let otp_ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));
    let Some(bin) = dream_cli_bin() else {
        eprintln!("SKIP dist_disconnect_node_diff: `dreamvm` binary not found.");
        return;
    };

    let o_noconnection = oracle_step("nodedown");
    assert_eq!(
        o_noconnection, "noconnection",
        "oracle nodedown reason must be noconnection"
    );

    let Some(cluster) = boot_cluster(&bin, &otp_ebins) else {
        return;
    };
    let Cluster {
        ref c1,
        ref c2,
        ref rt,
        ..
    } = cluster;

    rt.block_on(async {
        // n1's coordinator links to a fresh target on n2.
        rpc_drv(c1, "clear", vec![], "drv:clear/0")
            .await
            .expect("clear on n1");
        let target = spawn_target(c2, "drv:spawn_target/0 (disconnect_node)").await;
        rpc_drv(c1, "link_remote", vec![target.clone()], "drv:link_remote/1")
            .await
            .expect("link_remote on n1");

        // n1 force-disconnects n2 via the BIF. Returns `true` (n2 was connected).
        let disc = rpc_mfa(
            c1,
            "erlang",
            "disconnect_node",
            vec![Term::Atom(Atom::from_utf8(N2.as_bytes()).unwrap())],
            "erlang:disconnect_node/1",
        )
        .await
        .expect("disconnect_node on n1");
        let disc_atom = atom_str(&disc).unwrap_or_else(|| format!("{disc:?}"));
        println!("discnode disconnect_node -> {disc_atom}");
        assert_eq!(
            disc_atom, "true",
            "erlang:disconnect_node('n2') must return true when n2 is connected"
        );

        // The coordinator (linked to the n2 target) must now see a
        // `noconnection` EXIT -- the local erts_do_net_exits teardown that the
        // bare socket-close path leaked.
        let collected = rpc_drv(
            c1,
            "collect_exit",
            vec![target.clone(), Term::Integer(15000)],
            "drv:collect_exit/2 (disconnect_node)",
        )
        .await
        .expect("collect_exit on n1");
        let reason = atom_str(&collected).unwrap_or_else(|| format!("{collected:?}"));
        println!("discnode collect_exit -> {reason} (oracle: {o_noconnection})");
        assert_eq!(
            reason, o_noconnection,
            "disconnect_node: after n1 links a n2 pid then calls \
             erlang:disconnect_node('n2'), n1's coordinator must receive \
             {{'EXIT', Target, noconnection}} -- matching C BEAM (oracle: {o_noconnection})"
        );
    });
}
