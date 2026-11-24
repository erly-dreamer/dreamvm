//! Real-OTP cluster integration tests for `erly-cover-blocking`.
//!
//! These self-skip (via `OtpFixture::start` returning `None`) when `epmd` /
//! `erl` are absent, and otherwise run by default like the rest of the
//! realotp suite. `TEST_SERIAL_LOCK` serialises tests within this binary so
//! at most one three-node test runs at a time (three BEAMs each).
//!
//! These were formerly `#[ignore]`-gated, nominally for 3-BEAM weight. The
//! real reason they were unreliable was a connector that handed
//! dead-on-arrival connections to the pool: a same-name reconnect to a peer
//! that still held our prior `up` connection landed in net_kernel
//! `up_pending` limbo (handshake OK, never serviced/ticked), and the first
//! RPC then ate the full net_ticktime (~60s, sometimes 120s). The pool now
//! verifies liveness via `Pool::with_liveness_probe` (a `health_check` probe;
//! see `make_pool`) before declaring a peer `Up`, so it retries dead
//! connections in milliseconds instead. With that fixed they run reliably by
//! default.
//!
//! Three-fixture cluster scenario modelled on
//! `crates/erly-cluster-fanout/tests/realotp.rs`.
//!
//! # Design
//!
//! OTP's native coverage only instruments modules (re)loaded WHILE a coverage
//! mode is active. `ClusterCoverSession::begin` sets the mode on all peers.
//! After begin, we open per-peer auxiliary connections and use them to:
//!   1. reload `covworker` (instruments it under the active mode), and
//!   2. drive `covworker:go/0` a deterministic number of times per peer.
//!
//! The aux connections are independent `DistConnection` instances; they do not
//! interact with the pool that backs the `ClusterCoverSession`, so there is no
//! borrow conflict. The pool borrow lives only in the session's `&mut Pool<A>`
//! field.
//!
//! Scenarios:
//! 1. Three-node survey: `ClusterCoverSession::begin` + reload + drive + `survey()`
//!    -> all three nodes land in `FleetResult::successes`, each with a
//!    non-empty `covworker` coverage entry.
//! 2. One-node-down: all three nodes survive the first survey (with hits);
//!    drop one fixture mid-session; next survey reflects the disconnect (dropped
//!    node in failures or skipped, remaining two in successes).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use erly_cover_blocking::{
    AnchorPolicy, ClusterCoverSession, CoverConfig, CoverPath, CoverageMode, ModuleFilter,
};
use erly_dist::blocking::{DFlags, DistConnection, HandshakeIdentity, HandshakeRole};
use erly_dist::pool::blocking::{ConnectError, Pool, PoolConfig, PoolEvent, ReconnectPolicy};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_otp_harness::{
    OtpFixture, OtpNodeSpec, epmd_available, erl_available, expected_otp_major, otp_command,
    selected_otp_version,
};
use erly_symbols::{Atom, NodeName};

/// Serialise tests in this binary: at most one three-node test runs at a time.
static TEST_SERIAL_LOCK: Mutex<()> = Mutex::new(());

/// Per-RPC deadline: 30s rather than the 15s baseline; three-BEAM tests
/// CPU-starve under workspace-parallel preflight load while keeping sequential
/// survey phases strictly below nextest's 180s cap.
const TIMEOUT: Duration = Duration::from_secs(30);

const SHORT_TICK: Duration = Duration::from_millis(50);

const COVWORKER_SRC: &str = concat!(
    "-module(covworker).\n",
    "-export([go/0, helper/1]).\n",
    "go() -> helper(1) + helper(2) + helper(3).\n",
    "helper(X) -> X * 4.\n"
);

fn a(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn selected_otp_major() -> u32 {
    selected_otp_version()
        .as_deref()
        .and_then(|version| version.split('.').next())
        .and_then(|major| major.parse::<u32>().ok())
        .unwrap_or_else(expected_otp_major)
}

fn native_coverage_available() -> bool {
    selected_otp_major() >= 27
}

// ---------------------------------------------------------------------------
// covworker fixture
// ---------------------------------------------------------------------------

fn prepare_covworker(tmpdir: &str) -> Result<(), String> {
    use std::fs;
    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;
    let src = format!("{tmpdir}/covworker.erl");
    fs::write(&src, COVWORKER_SRC).map_err(|e| format!("write {src}: {e}"))?;
    let status = otp_command("erlc")
        .args(["+line_coverage", "-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("erlc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("erlc failed: {status}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Connector factory (for pool)
// ---------------------------------------------------------------------------

struct PeerConnectInfo {
    peer: NodeName,
    cookie: String,
    opts: erly_dist::blocking::ConnectOptions,
    identity_short: String,
}

impl PeerConnectInfo {
    fn from_fixture(fixture: &OtpFixture, local_short: &str) -> Self {
        Self {
            peer: fixture.peer_node_name(),
            cookie: fixture.cookie().to_owned(),
            opts: fixture.connect_options(),
            identity_short: local_short.to_owned(),
        }
    }

    fn connect(&self) -> Result<DistConnection, ConnectError> {
        let local_node = NodeName::parse(&format!("{}@127.0.0.1", self.identity_short)).unwrap();
        let identity =
            HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
        // Just establish the connection. Liveness is verified by the pool's
        // `with_liveness_probe` hook (see `make_pool`), which the pool runs on
        // the result before declaring the peer `Up` -- the recommended,
        // enforced form of the "connector must return a live connection"
        // contract.
        erly_dist::blocking::connect(&identity, &self.peer, &self.cookie, &self.opts)
            .map_err(ConnectError::new)
    }
}

fn make_connector_3(
    f1: &OtpFixture,
    f2: &OtpFixture,
    f3: &OtpFixture,
    local_short: &str,
) -> impl Fn(&NodeName) -> Result<DistConnection, ConnectError> + Send + Sync + 'static {
    let info1 = PeerConnectInfo::from_fixture(f1, local_short);
    let info2 = PeerConnectInfo::from_fixture(f2, local_short);
    let info3 = PeerConnectInfo::from_fixture(f3, local_short);
    move |node: &NodeName| {
        if *node == info1.peer {
            info1.connect()
        } else if *node == info2.peer {
            info2.connect()
        } else if *node == info3.peer {
            info3.connect()
        } else {
            Err(ConnectError::message(format!("unknown peer: {node}")))
        }
    }
}

fn drain_until_peers_up(
    pool: &mut Pool<DistConnection>,
    peers: &[NodeName],
    deadline: Instant,
) -> Vec<PoolEvent> {
    let mut all: Vec<PoolEvent> = Vec::new();
    while Instant::now() < deadline {
        let events = pool.poll_events(SHORT_TICK);
        all.extend(events);
        let up_count = all
            .iter()
            .filter(|e| {
                if let PoolEvent::PeerUp { node, .. } = e {
                    peers.contains(node)
                } else {
                    false
                }
            })
            .count();
        if up_count >= peers.len() {
            return all;
        }
    }
    all
}

fn local_caller(local_short: &str) -> LocalCaller {
    let node = NodeName::parse(&format!("{local_short}@127.0.0.1")).unwrap();
    LocalCaller::try_from_raw(node, 1).expect("nonzero literal")
}

fn make_pool(
    f1: &OtpFixture,
    f2: &OtpFixture,
    f3: &OtpFixture,
    local_short: &str,
) -> (Pool<DistConnection>, NodeName, NodeName, NodeName) {
    let peer1 = f1.peer_node_name();
    let peer2 = f2.peer_node_name();
    let peer3 = f3.peer_node_name();
    let connector = make_connector_3(f1, f2, f3, local_short);
    let config = PoolConfig {
        reconnect: ReconnectPolicy::FixedDelay {
            delay: Duration::from_secs(1),
            max_attempts: None,
        },
        tick_interval: SHORT_TICK,
        max_pending_events: 512,
        fan_out_wait_connecting: false,
        jitter_seed: None,
    };
    // Verify liveness before the pool declares a peer `Up`. A completed dist
    // handshake does NOT mean the connection will be serviced: a same-name
    // reconnect to a peer that still holds our prior `up` connection is parked
    // in net_kernel `up_pending` limbo (handshaked, never serviced/ticked)
    // until the peer's own net_ticktime (~60s) evicts the stale entry, and an
    // early-life connection can be closed outright. `health_check` (a real
    // `erlang:node/0` RPC) surfaces both fast -- already-closed in
    // microseconds, up_pending at the probe timeout -- so the pool retries
    // with a fresh connect instead of handing out a dead connection whose
    // first RPC eats the full net_ticktime.
    let local_caller = {
        let ln = NodeName::parse(&format!("{local_short}@127.0.0.1")).unwrap();
        erly_dist::rpc::LocalCaller::try_from_raw(ln, 1).expect("nonzero creation")
    };
    let mut pool = Pool::with_connector(config, local_caller, connector).with_liveness_probe(
        |conn: &mut DistConnection| {
            conn.health_check(Duration::from_secs(2))
                .map(|_| ())
                .map_err(ConnectError::new)
        },
    );
    pool.add_peer(peer1.clone());
    pool.add_peer(peer2.clone());
    pool.add_peer(peer3.clone());
    (pool, peer1, peer2, peer3)
}

// ---------------------------------------------------------------------------
// Auxiliary connection helpers (per-peer reload + drive, independent of pool)
// ---------------------------------------------------------------------------

/// Open an auxiliary connection to `fixture` using `local_short` as the local
/// identity short name. Returns `(conn, rpc)`.
///
/// Uses the same connection path as the single-peer realotp tests: builds a
/// `HandshakeIdentity` via `fixture.local_identity` and calls
/// `erly_dist::blocking::connect` directly.
fn aux_connect(fixture: &OtpFixture, local_short: &str) -> Result<(DistConnection, Rpc), String> {
    let local = fixture.local_identity(local_short);
    let peer = fixture.peer_node_name();
    let conn =
        erly_dist::blocking::connect(&local, &peer, fixture.cookie(), &fixture.connect_options())
            .map_err(|e| format!("aux_connect {peer}: {e}"))?;
    let lc = LocalCaller::try_from(&local).map_err(|e| format!("local_caller: {e}"))?;
    let rpc = Rpc::new(lc, false);
    Ok((conn, rpc))
}

/// Drain one pending RPC reply on (rpc, conn). Returns `None` if the
/// connection closed before the reply arrived (transient; caller can retry).
fn recv_reply_or_closed(
    rpc: &mut Rpc,
    conn: &mut DistConnection,
    pending_id: erly_dist::rpc::PendingId,
) -> Result<Option<Term>, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Err("recv_reply timeout".to_owned());
        }
        let events = conn
            .poll(Duration::from_millis(200))
            .map_err(|e| format!("poll: {e}"))?;
        for ev in events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            conn.send(out).map_err(|e| format!("send outbound: {e}"))?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(Some(reply)),
            Status::Pending => {}
            // Closed before reply arrived -- transient; caller retries.
            Status::Unknown => return Ok(None),
        }
    }
}

/// Reload `covworker` via `code:load_binary` (instrument under active mode).
///
/// Uses the same retry loop as `OtpFixture::compile_and_load`: fresh connection
/// per attempt. The BEAM bytes were compiled with `+line_coverage` and read
/// from the pre-prepared tmpdir. Retry absorbs the transient `DistEvent::Closed`
/// race that can fire on a freshly-opened dist connection.
fn reload_covworker_retry(fixture: &OtpFixture, tmpdir: &str, attempt_short_prefix: &str) {
    use std::thread;
    let beam_path = format!("{tmpdir}/covworker.beam");
    let beam_bytes =
        std::fs::read(&beam_path).unwrap_or_else(|e| panic!("read covworker.beam: {e}"));

    // Charlist path for code:load_binary/3 (OTP expects file:filename()).
    let path_charlist: Vec<Term> = beam_path
        .as_bytes()
        .iter()
        .map(|b| Term::SmallInteger(*b))
        .collect();
    let path_term = Term::List {
        elements: path_charlist,
        tail: Box::new(Term::Nil),
    };

    let deadline = Instant::now() + TIMEOUT;
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        assert!(
            Instant::now() < deadline,
            "reload_covworker_retry: overall deadline exceeded"
        );

        let short = format!("{attempt_short_prefix}_{attempt}");
        let (mut conn, mut rpc) = match aux_connect(fixture, &short) {
            Ok(v) => v,
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };

        let args = Term::List {
            elements: vec![
                Term::Atom(a("covworker")),
                path_term.clone(),
                Term::Binary(beam_bytes.clone()),
            ],
            tail: Box::new(Term::Nil),
        };
        let (pending_id, msg) = rpc.call(a("code"), a("load_binary"), args);
        if conn.send(msg).is_err() {
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        match recv_reply_or_closed(&mut rpc, &mut conn, pending_id) {
            Err(e) => panic!("reload_covworker_retry: {e}"),
            Ok(None) => {
                // DistEvent::Closed before reply -- retry with fresh connection.
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Ok(Some(reply)) => {
                // {module, covworker} -> success.
                match &reply {
                    Term::Tuple(elems) if elems.len() == 2 => {
                        if matches!(&elems[0], Term::Atom(atom) if atom.as_str() == "module") {
                            return;
                        }
                        panic!("reload_covworker_retry: unexpected reply: {reply:?}");
                    }
                    _ => panic!("reload_covworker_retry: unexpected reply: {reply:?}"),
                }
            }
        }
    }
}

/// Drive `covworker:go/0` exactly `n` times on `fixture`.
///
/// Retries with a fresh connection if `DistEvent::Closed` fires transiently.
/// On a successful connection, all `n` calls are driven before returning.
fn drive_covworker_retry(fixture: &OtpFixture, n: u32, attempt_short_prefix: &str) {
    use std::thread;
    let deadline = Instant::now() + TIMEOUT;
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        assert!(
            Instant::now() < deadline,
            "drive_covworker_retry: overall deadline exceeded"
        );

        let short = format!("{attempt_short_prefix}_{attempt}");
        let (mut conn, mut rpc) = match aux_connect(fixture, &short) {
            Ok(v) => v,
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };

        let mut ok = true;
        for _ in 0..n {
            let (pending_id, msg) = rpc.call(a("covworker"), a("go"), Term::Nil);
            if conn.send(msg).is_err() {
                ok = false;
                break;
            }
            match recv_reply_or_closed(&mut rpc, &mut conn, pending_id) {
                Err(e) => panic!("drive_covworker_retry: {e}"),
                Ok(None) => {
                    ok = false;
                    break;
                }
                Ok(Some(_)) => {}
            }
        }
        if ok {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Compile covworker.erl with `+debug_info` for form-patch cluster tests.
///
/// Form-patch requires the full abstract_code in the Dbgi chunk; `+line_coverage`
/// strips it to `none`, so `+debug_info` is the right flag here.
fn prepare_covworker_debug_info(tmpdir: &str) -> Result<(), String> {
    use std::fs;
    fs::create_dir_all(tmpdir).map_err(|e| format!("mkdir {tmpdir}: {e}"))?;
    let src = format!("{tmpdir}/covworker.erl");
    fs::write(&src, COVWORKER_SRC).map_err(|e| format!("write {src}: {e}"))?;
    let status = otp_command("erlc")
        .args(["+debug_info", "-o", tmpdir, &src])
        .status()
        .map_err(|e| format!("erlc spawn: {e}"))?;
    if !status.success() {
        return Err(format!("erlc failed: {status}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Start a cover node with covworker pre-loaded (pre-instrumentation)
// ---------------------------------------------------------------------------

fn start_cover_node(name: &str, tmpdir: &str) -> Option<OtpFixture> {
    // Pre-load covworker before begin so the test can verify that the
    // reload-after-begin pattern is required. The pre-loaded copy is NOT
    // instrumented; after begin + reload it becomes instrumented.
    let eval = format!(
        "true = code:add_path(\"{tmpdir}\"), \
         {{module, covworker}} = code:load_file(covworker), \
         timer:sleep(infinity)."
    );
    OtpFixture::start(
        &OtpNodeSpec::new(name)
            .eval(eval)
            .readiness_timeout(Duration::from_secs(15)),
    )
}

// ---------------------------------------------------------------------------
// Scenario 1: three-node survey, all succeed with non-empty covworker entries
// ---------------------------------------------------------------------------

/// Three-node survey: begin + per-peer reload + per-peer drive + survey.
///
/// All three peers land in `FleetResult::successes`; each has a non-empty
/// `covworker` coverage entry (confirming the module was instrumented and hit).
#[test]
fn three_node_survey_all_succeed() {
    if !native_coverage_available() {
        return;
    }
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let tmpdir = "/tmp/erly_covcluster1";
    if prepare_covworker(tmpdir).is_err() {
        return;
    }

    let f1 = match start_cover_node("covcluster1a", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster1b", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster1c", tmpdir) {
        Some(f) => f,
        None => return,
    };

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster1_client");

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    let lc = local_caller("covcluster1_client");
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::FunctionCounters,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, TIMEOUT)
        .expect("ClusterCoverSession::begin");

    // Reload covworker on each peer (instruments it under the active mode) and
    // drive 3 calls per peer. Each operation uses its own retry-capable helper
    // that opens a fresh connection per attempt -- this absorbs the transient
    // `DistEvent::Closed` race that can fire on a freshly-opened dist connection
    // (same pattern as OtpFixture::compile_and_load).
    reload_covworker_retry(&f1, tmpdir, "covcluster1_rel_f1");
    reload_covworker_retry(&f2, tmpdir, "covcluster1_rel_f2");
    reload_covworker_retry(&f3, tmpdir, "covcluster1_rel_f3");

    drive_covworker_retry(&f1, 3, "covcluster1_drv_f1");
    drive_covworker_retry(&f2, 3, "covcluster1_drv_f2");
    drive_covworker_retry(&f3, 3, "covcluster1_drv_f3");

    let result = session.survey(TIMEOUT);

    // All three peers must succeed.
    assert_eq!(
        result.successes.len(),
        3,
        "expected 3 successes; failures={:?} skipped={:?}",
        result.failures,
        result.skipped,
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    // Each peer's snapshot must have a non-empty covworker entry with hits.
    for (node, snap) in &result.successes {
        let cov_mod = snap
            .modules
            .iter()
            .find(|m| m.module.as_str() == "covworker")
            .unwrap_or_else(|| {
                panic!(
                    "peer {node}: covworker not in snapshot; modules={:?}",
                    snap.modules
                        .iter()
                        .map(|m| m.module.as_str())
                        .collect::<Vec<_>>()
                )
            });
        // Native function-counters mode populates `hit` / `call_count` at
        // the function level; per-clause data is empty (no clause dimension
        // in OTP's BIF). Either route is honoured here.
        let has_hits = cov_mod.functions.iter().any(|fc| {
            fc.hit == Some(true)
                || fc.call_count.unwrap_or(0) > 0
                || fc.clauses.iter().any(|c| c.hit)
        });
        assert!(
            has_hits,
            "peer {node}: expected hits in covworker coverage after 3 calls; cov_mod={cov_mod:?}"
        );
    }

    let _ = session.end(TIMEOUT);
}

// ---------------------------------------------------------------------------
// Scenario 2: one node down mid-session
// ---------------------------------------------------------------------------

/// Drop one fixture mid-session; next survey reflects the disconnect.
///
/// After f3 is dropped: peer3 lands in failures or skipped (timing-dependent);
/// the other two remain in successes.
#[test]
fn one_node_down_mid_session_lands_in_non_successes() {
    if !native_coverage_available() {
        return;
    }
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let tmpdir = "/tmp/erly_covcluster2";
    if prepare_covworker(tmpdir).is_err() {
        return;
    }

    let f1 = match start_cover_node("covcluster2a", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster2b", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster2c", tmpdir) {
        Some(f) => f,
        None => return,
    };

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster2_client");

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    let lc = local_caller("covcluster2_client");
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::FunctionCounters,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, TIMEOUT)
        .expect("ClusterCoverSession::begin");

    // Reload and drive each peer (retry-capable to absorb transient Closed races).
    reload_covworker_retry(&f1, tmpdir, "covcluster2_rel_f1");
    reload_covworker_retry(&f2, tmpdir, "covcluster2_rel_f2");
    reload_covworker_retry(&f3, tmpdir, "covcluster2_rel_f3");

    drive_covworker_retry(&f1, 3, "covcluster2_drv_f1");
    drive_covworker_retry(&f2, 3, "covcluster2_drv_f2");
    drive_covworker_retry(&f3, 3, "covcluster2_drv_f3");

    // Initial survey: all three should succeed with non-empty snapshots.
    let r1 = session.survey(TIMEOUT);
    assert_eq!(
        r1.successes.len(),
        3,
        "pre-drop: expected 3 successes: failures={:?} skipped={:?}",
        r1.failures,
        r1.skipped,
    );

    // Drop f3 to kill the third peer. The aux connection to f3 was already
    // closed when its block scope ended above; we only need to kill the OTP
    // process itself to trigger a pool-side disconnect.
    drop(f3);
    // Give the OS a moment to send TCP FIN before the next survey fires.
    std::thread::sleep(Duration::from_millis(500));

    let r2 = session.survey(TIMEOUT);

    // peer3 must land in failures or skipped; remaining two in successes.
    let non_success = r2.failures.len() + r2.skipped.len();
    assert_eq!(
        r2.successes.len(),
        2,
        "expected 2 successes after f3 dropped: {:?}",
        r2,
    );
    assert_eq!(
        non_success, 1,
        "expected exactly 1 failure or skipped for the dead peer: \
         failures={:?} skipped={:?}",
        r2.failures, r2.skipped,
    );

    let _ = session.end(TIMEOUT);
}

// ---------------------------------------------------------------------------
// Scenario 3: three-node form-patch survey, all succeed
// ---------------------------------------------------------------------------

/// Three-node cluster form-patch survey: begin (FormPatch + RequireAnchor) +
/// per-peer drive + survey -> all three peers succeed with non-empty covworker
/// form-patch coverage entries.
///
/// Form-patch works on already-loaded modules: `begin` ships the instrumented
/// source to `erly_companion:cover_instrument/3` via the per-peer anchor
/// (installed by `RequireAnchor`). No reload is required after begin.
#[test]
fn three_node_form_patch_survey_all_succeed() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let tmpdir = "/tmp/erly_covcluster3";
    if prepare_covworker_debug_info(tmpdir).is_err() {
        return;
    }

    let f1 = match start_cover_node("covcluster3a", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster3b", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster3c", tmpdir) {
        Some(f) => f,
        None => return,
    };

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster3_client");

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    let lc = local_caller("covcluster3_client");
    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    // begin: RequireAnchor installs the companion per peer; form-patch
    // instruments covworker via cover_instrument on each peer. No reload needed.
    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, TIMEOUT)
        .expect("ClusterCoverSession::begin (form-patch)");

    // Drive 3 calls per peer. No reload needed -- begin already instrumented
    // covworker on each peer via cover_instrument.
    drive_covworker_retry(&f1, 3, "covcluster3_drv_f1");
    drive_covworker_retry(&f2, 3, "covcluster3_drv_f2");
    drive_covworker_retry(&f3, 3, "covcluster3_drv_f3");

    let result = session.survey(TIMEOUT);

    // All three peers must succeed.
    assert_eq!(
        result.successes.len(),
        3,
        "form-patch: expected 3 successes; failures={:?} skipped={:?}",
        result.failures,
        result.skipped,
    );
    assert!(result.failures.is_empty());
    assert!(result.skipped.is_empty());

    // Each peer's snapshot must have a non-empty covworker entry with hits.
    for (node, snap) in &result.successes {
        let cov_mod = snap
            .modules
            .iter()
            .find(|m| m.module.as_str() == "covworker")
            .unwrap_or_else(|| {
                panic!(
                    "form-patch: peer {node}: covworker not in snapshot; modules={:?}",
                    snap.modules
                        .iter()
                        .map(|m| m.module.as_str())
                        .collect::<Vec<_>>()
                )
            });
        let has_hits = cov_mod
            .functions
            .iter()
            .any(|fc| fc.clauses.iter().any(|c| c.hit));
        assert!(
            has_hits,
            "form-patch: peer {node}: expected hits in covworker after 3 calls; cov_mod={cov_mod:?}"
        );
    }

    let _ = session.end(TIMEOUT);
}

// ---------------------------------------------------------------------------
// Scenario 4: form-patch, one node down mid-session
// ---------------------------------------------------------------------------

/// Drop one fixture mid-session (form-patch path); next survey reflects the
/// disconnect -- dropped peer lands in failures or skipped, other two succeed.
#[test]
fn form_patch_one_node_down_mid_session() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let tmpdir = "/tmp/erly_covcluster4";
    if prepare_covworker_debug_info(tmpdir).is_err() {
        return;
    }

    let f1 = match start_cover_node("covcluster4a", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster4b", tmpdir) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster4c", tmpdir) {
        Some(f) => f,
        None => return,
    };

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster4_client");

    let deadline = Instant::now() + TIMEOUT;
    drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );

    let lc = local_caller("covcluster4_client");
    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, TIMEOUT)
        .expect("ClusterCoverSession::begin (form-patch node-down)");

    // Drive 3 calls per peer before the first survey.
    drive_covworker_retry(&f1, 3, "covcluster4_drv_f1");
    drive_covworker_retry(&f2, 3, "covcluster4_drv_f2");
    drive_covworker_retry(&f3, 3, "covcluster4_drv_f3");

    // Initial survey: all three should succeed.
    let r1 = session.survey(TIMEOUT);
    assert_eq!(
        r1.successes.len(),
        3,
        "form-patch pre-drop: expected 3 successes: failures={:?} skipped={:?}",
        r1.failures,
        r1.skipped,
    );

    // Drop f3 to kill the third peer.
    drop(f3);
    // Give the OS a moment to send TCP FIN before the next survey fires.
    std::thread::sleep(Duration::from_millis(500));

    let r2 = session.survey(TIMEOUT);

    // peer3 must land in failures or skipped; remaining two in successes.
    let non_success = r2.failures.len() + r2.skipped.len();
    assert_eq!(
        r2.successes.len(),
        2,
        "form-patch: expected 2 successes after f3 dropped: {:?}",
        r2,
    );
    assert_eq!(
        non_success, 1,
        "form-patch: expected exactly 1 failure or skipped for the dead peer: \
         failures={:?} skipped={:?}",
        r2.failures, r2.skipped,
    );

    let _ = session.end(TIMEOUT);
}
