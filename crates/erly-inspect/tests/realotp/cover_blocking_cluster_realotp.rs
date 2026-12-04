use std::sync::Mutex;
use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, epmd_available, erl_available, expected_otp_major, otp_command,
    selected_otp_version,
};
use erly_dist::blocking::{DFlags, DistConnection, HandshakeIdentity, HandshakeRole};
use erly_dist::pool::blocking::{ConnectError, Pool, PoolConfig, PoolEvent, ReconnectPolicy};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_inspect::cover::blocking::{
    AnchorPolicy, ClusterCoverSession, CoverConfig, CoverPath, CoverageMode, ModuleFilter,
};
use erly_symbols::{Atom, NodeName};

/// Serialise tests in this binary: at most one three-node test runs at a time.
static TEST_SERIAL_LOCK: Mutex<()> = Mutex::new(());

/// Whole-test budget. The sequential phases (node startup, readiness,
/// per-peer reload + drive, survey, end) share one countdown so the
/// nominal total stays below nextest's 180s cap (60s x 3
/// terminate-after) even when several phases run long under
/// workspace-parallel load; the previous per-phase 30s budgets summed
/// to 210s+ before counting startup.
const OVERALL: Duration = Duration::from_secs(150);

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
) -> Vec<NodeName> {
    // Track *current* readiness per peer: a cumulative count of PeerUp
    // events is satisfied by repeated flaps of one peer, and callers
    // receive the peers actually up so they can assert readiness.
    let mut currently_up: Vec<NodeName> = Vec::new();
    while Instant::now() < deadline {
        let events = pool.poll_events(SHORT_TICK);
        for event in events {
            match event {
                PoolEvent::PeerUp { node, .. } if peers.contains(&node) => {
                    if !currently_up.contains(&node) {
                        currently_up.push(node);
                    }
                }
                PoolEvent::PeerDown { node, .. } => {
                    currently_up.retain(|up| up != &node);
                }
                _ => {}
            }
        }
        if peers.iter().all(|peer| currently_up.contains(peer)) {
            return currently_up;
        }
    }
    currently_up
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
fn aux_connect(
    fixture: &OtpFixture,
    local_short: &str,
    budget: Duration,
) -> Result<(DistConnection, Rpc), String> {
    let local = fixture.local_identity(local_short);
    let peer = fixture.peer_node_name();
    // The connect must not outlive the caller's allowance: cap the
    // fixture's default connect timeout at what remains.
    let mut opts = fixture.connect_options();
    opts.connect_timeout = opts.connect_timeout.min(budget);
    let conn = erly_dist::blocking::connect(&local, &peer, fixture.cookie(), &opts)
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
    deadline: Instant,
) -> Result<Option<Term>, String> {
    loop {
        // Absolute deadline: a receive admitted near the fleet deadline
        // cannot start a fresh budget of its own.
        if Instant::now() >= deadline {
            return Err("recv_reply timeout".to_owned());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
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
            // The pending entry is gone. In this loop that only happens
            // when a Closed event drained it (`Rpc::on_disconnect`); an
            // untracked correlation would be a driver bug, so assert the
            // claim instead of silently treating it as a transient close.
            Status::Unknown => {
                assert!(
                    rpc.close_reason().is_some(),
                    "pending id {pending_id:?} vanished without an observed close"
                );
                return Ok(None);
            }
        }
    }
}

/// Reload `covworker` via `code:load_binary` (instrument under active mode).
///
/// Uses the same retry loop as `OtpFixture::compile_and_load`: fresh connection
/// per attempt. The BEAM bytes were compiled with `+line_coverage` and read
/// from the pre-prepared tmpdir. Retry absorbs the transient `DistEvent::Closed`
/// race that can fire on a freshly-opened dist connection.
fn reload_covworker_retry(
    fixture: &OtpFixture,
    tmpdir: &str,
    attempt_short_prefix: &str,
    budget: Duration,
) {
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

    let deadline = Instant::now() + budget;
    let mut attempt: u32 = 0;
    let mut last_failure = String::from("no attempt completed");
    loop {
        attempt += 1;
        assert!(
            Instant::now() < deadline,
            "reload_covworker_retry: overall deadline exceeded \
             (last failure: {last_failure})"
        );

        let short = format!("{attempt_short_prefix}_{attempt}");
        let connect_budget = deadline.saturating_duration_since(Instant::now());
        let (mut conn, mut rpc) = match aux_connect(fixture, &short, connect_budget) {
            Ok(v) => v,
            Err(e) => {
                last_failure = e;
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
        if let Err(e) = conn.send(msg) {
            last_failure = format!("send load_binary: {e}");
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        match recv_reply_or_closed(&mut rpc, &mut conn, pending_id, deadline) {
            Err(e) => panic!("reload_covworker_retry: {e}"),
            Ok(None) => {
                // Observed disconnect before reply; retry with a fresh
                // connection.
                last_failure = "connection closed before reply".to_owned();
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Ok(Some(reply)) => {
                // {module, covworker} -> success; the acknowledged module
                // must be the one this helper requested.
                match &reply {
                    Term::Tuple(elems) if elems.len() == 2 => {
                        if matches!(&elems[0], Term::Atom(atom) if atom.as_str() == "module")
                            && matches!(&elems[1], Term::Atom(m) if m.as_str() == "covworker")
                        {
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

/// Drive `covworker:go/0` until `n` replies are acknowledged on `fixture`.
///
/// Retries with a fresh connection if the connection closes transiently.
/// On a successful connection, all `n` calls are driven before returning.
/// Acknowledged calls are retained as progress across attempts: a retry
/// re-drives only the calls whose replies were never observed. The
/// workload is therefore **at-least-once across a reconnect**: the first
/// unanswered call may have executed on the peer before its reply was
/// lost, and it is driven again on the fresh connection. The coverage
/// assertions accept any hit, so a duplicate execution cannot fail the
/// test; they would catch the opposite (zero hits).
fn drive_covworker_retry(
    fixture: &OtpFixture,
    n: u32,
    attempt_short_prefix: &str,
    budget: Duration,
) {
    use std::thread;
    let deadline = Instant::now() + budget;
    let mut attempt: u32 = 0;
    let mut first_unanswered: u32 = 0;
    let mut last_failure = String::from("no attempt completed");
    loop {
        attempt += 1;
        assert!(
            Instant::now() < deadline,
            "drive_covworker_retry: overall deadline exceeded (last failure: {last_failure})"
        );

        let short = format!("{attempt_short_prefix}_{attempt}");
        let connect_budget = deadline.saturating_duration_since(Instant::now());
        let (mut conn, mut rpc) = match aux_connect(fixture, &short, connect_budget) {
            Ok(v) => v,
            Err(e) => {
                last_failure = e;
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };

        let mut progress = true;
        let mut call = first_unanswered;
        while call < n {
            let (pending_id, msg) = rpc.call(a("covworker"), a("go"), Term::Nil);
            if let Err(e) = conn.send(msg) {
                first_unanswered = call;
                last_failure = format!("send go call {call}: {e}");
                progress = false;
                break;
            }
            match recv_reply_or_closed(&mut rpc, &mut conn, pending_id, deadline) {
                Err(e) => panic!("drive_covworker_retry: {e}"),
                Ok(None) => {
                    // Observed disconnect before the reply: call `call`
                    // may or may not have executed on the peer, so it
                    // stays the first unanswered call on the retry.
                    first_unanswered = call;
                    last_failure = format!("connection closed before go call {call} replied");
                    progress = false;
                    break;
                }
                Ok(Some(reply)) => {
                    // go() returns helper(1) + helper(2) + helper(3) = 24;
                    // classify the workload reply instead of accepting any
                    // term as completion.
                    assert!(
                        matches!(reply, Term::SmallInteger(24) | Term::Integer(24)),
                        "drive_covworker_retry: unexpected covworker:go reply \
                         (expected 24): {reply:?}"
                    );
                }
            }
            call += 1;
        }
        if progress {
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

fn start_cover_node(name: &str, tmpdir: &str, budget: Duration) -> Option<OtpFixture> {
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
            // The whole-test countdown owns node startup: never let one
            // readiness gate exceed the remaining budget.
            .readiness_timeout(budget.min(Duration::from_secs(15))),
    )
}

/// Wait until the peer's eval has loaded `covworker`: `code:is_loaded/1`
/// must answer `{file, _}`. The harness readiness gate only observes
/// `kernel`/`stdlib`, and the eval action runs after the boot script, so
/// the fleet tests must observe the worker load themselves before begin
/// (and especially form-patch, which instruments already-loaded modules)
/// can rely on it.
fn wait_covworker_loaded(fixture: &OtpFixture, budget: Duration) {
    use std::thread;
    let deadline = Instant::now() + budget;
    loop {
        assert!(
            Instant::now() < deadline,
            "covworker preload not observed on the peer within the remaining budget"
        );
        let attempt_short = crate::unique_client_name("covwait");
        let connect_budget = deadline.saturating_duration_since(Instant::now());
        if let Ok((mut conn, mut rpc)) = aux_connect(fixture, &attempt_short, connect_budget) {
            let args = Term::List {
                elements: vec![Term::Atom(a("covworker"))],
                tail: Box::new(Term::Nil),
            };
            let (pending_id, msg) = rpc.call(a("code"), a("is_loaded"), args);
            if conn.send(msg).is_ok() {
                match recv_reply_or_closed(&mut rpc, &mut conn, pending_id, deadline) {
                    Err(e) => panic!("covworker preload probe failed: {e}"),
                    Ok(Some(reply)) => match &reply {
                        Term::Tuple(elems)
                            if !elems.is_empty()
                                && matches!(&elems[0], Term::Atom(tag) if tag.as_str() == "file") =>
                        {
                            return;
                        }
                        // `false` = not loaded yet; keep waiting.
                        Term::Atom(tag) if tag.as_str() == "false" => {}
                        other => panic!("unexpected code:is_loaded reply: {other:?}"),
                    },
                    // Observed disconnect: transient on a fresh dist
                    // connection; retry below.
                    Ok(None) => {}
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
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

    // One whole-test countdown: every sequential phase below draws from
    // the remaining allowance instead of allocating its own fresh budget.
    let deadline = Instant::now() + OVERALL;
    let remaining = || deadline.saturating_duration_since(Instant::now());

    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    // After the toolchain gates above, a compile failure is a genuine
    // setup error, not an unavailable prerequisite: report it.
    prepare_covworker(tmpdir).unwrap_or_else(|e| panic!("prepare_covworker failed: {e}"));

    let f1 = match start_cover_node("covcluster1a", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster1b", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster1c", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    // The fixtures' eval (which loads covworker) runs after the harness's
    // kernel/stdlib readiness gate; observe the load before relying on it.
    wait_covworker_loaded(&f1, remaining());
    wait_covworker_loaded(&f2, remaining());
    wait_covworker_loaded(&f3, remaining());

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster1_client");

    let up = drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );
    assert_eq!(
        up.len(),
        3,
        "all three peers must be concurrently up; got {up:?}"
    );

    let lc = local_caller("covcluster1_client");
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::FunctionCounters,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, remaining())
        .expect("ClusterCoverSession::begin");

    // Reload covworker on each peer (instruments it under the active mode) and
    // drive 3 calls per peer. Each operation uses its own retry-capable helper
    // that opens a fresh connection per attempt -- this absorbs the transient
    // close race that can fire on a freshly-opened dist connection (same
    // pattern as OtpFixture::compile_and_load).
    reload_covworker_retry(&f1, tmpdir, "covcluster1_rel_f1", remaining());
    reload_covworker_retry(&f2, tmpdir, "covcluster1_rel_f2", remaining());
    reload_covworker_retry(&f3, tmpdir, "covcluster1_rel_f3", remaining());

    drive_covworker_retry(&f1, 3, "covcluster1_drv_f1", remaining());
    drive_covworker_retry(&f2, 3, "covcluster1_drv_f2", remaining());
    drive_covworker_retry(&f3, 3, "covcluster1_drv_f3", remaining());

    let result = session.survey(remaining());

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

    // The end fan-out must itself succeed on all three peers: its snapshot
    // and teardown both ran, and no peer was left behind.
    let end = session.end(remaining());
    assert_eq!(
        end.successes.len(),
        3,
        "expected 3 end successes; failures={:?} skipped={:?}",
        end.failures,
        end.skipped,
    );
    assert!(end.failures.is_empty());
    assert!(end.skipped.is_empty());

    // Fleet end must reset the peer's node-global coverage mode on the
    // native path even without an anchor: code loaded on the peers after
    // the session must not be instrumented. (The single-target session's
    // native teardown does this directly; the fleet session has no Drop
    // fallback, so `end` owns the reset.)
    for (idx, f) in [&f1, &f2, &f3].iter().enumerate() {
        let short = format!("covcluster1_mode_probe_{idx}");
        let (mut conn, mut rpc) = aux_connect(f, &short, remaining()).expect("mode probe connect");
        let (pending_id, msg) = rpc.call(a("code"), a("get_coverage_mode"), Term::Nil);
        conn.send(msg).expect("send mode probe");
        let reply = recv_reply_or_closed(
            &mut rpc,
            &mut conn,
            pending_id,
            Instant::now() + remaining(),
        )
        .expect("mode probe drive")
        .expect("mode probe reply");
        assert!(
            matches!(&reply, Term::Atom(atom) if atom.as_str() == "none"),
            "coverage mode must reset to none after fleet end, got {reply:?}"
        );
    }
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

    // One whole-test countdown shared by every sequential phase.
    let deadline = Instant::now() + OVERALL;
    let remaining = || deadline.saturating_duration_since(Instant::now());

    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    prepare_covworker(tmpdir).unwrap_or_else(|e| panic!("prepare_covworker failed: {e}"));

    let f1 = match start_cover_node("covcluster2a", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster2b", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster2c", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    wait_covworker_loaded(&f1, remaining());
    wait_covworker_loaded(&f2, remaining());
    wait_covworker_loaded(&f3, remaining());

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster2_client");

    let up = drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );
    assert_eq!(
        up.len(),
        3,
        "all three peers must be concurrently up; got {up:?}"
    );

    let lc = local_caller("covcluster2_client");
    let config = CoverConfig {
        path: CoverPath::Native,
        mode: CoverageMode::FunctionCounters,
        anchor_policy: AnchorPolicy::NoAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, remaining())
        .expect("ClusterCoverSession::begin");

    // Reload and drive each peer (retry-capable to absorb transient close races).
    reload_covworker_retry(&f1, tmpdir, "covcluster2_rel_f1", remaining());
    reload_covworker_retry(&f2, tmpdir, "covcluster2_rel_f2", remaining());
    reload_covworker_retry(&f3, tmpdir, "covcluster2_rel_f3", remaining());

    drive_covworker_retry(&f1, 3, "covcluster2_drv_f1", remaining());
    drive_covworker_retry(&f2, 3, "covcluster2_drv_f2", remaining());
    drive_covworker_retry(&f3, 3, "covcluster2_drv_f3", remaining());

    // Initial survey: all three should succeed with non-empty snapshots.
    let r1 = session.survey(remaining());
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

    let r2 = session.survey(remaining());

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

    // The surviving two peers must tear down cleanly and the dropped peer
    // alone must land out: compare identities, not counts, so a success
    // for the dead peer paired with a failure for a survivor cannot pass.
    let end = session.end(remaining());
    let mut ended: Vec<NodeName> = end.successes.iter().map(|(n, _)| n.clone()).collect();
    ended.sort();
    let mut survivors = vec![peer1.clone(), peer2.clone()];
    survivors.sort();
    assert_eq!(
        ended, survivors,
        "expected the surviving peers to end cleanly: failures={:?} skipped={:?}",
        end.failures, end.skipped,
    );
    let mut landed_out: Vec<NodeName> = end
        .failures
        .iter()
        .map(|(n, _)| n.clone())
        .chain(end.skipped.iter().map(|(n, _)| n.clone()))
        .collect();
    landed_out.sort();
    assert_eq!(
        landed_out,
        vec![peer3.clone()],
        "expected exactly the dropped peer to land out at end"
    );
}

// ---------------------------------------------------------------------------
// Scenario 3: three-node form-patch survey, all succeed
// ---------------------------------------------------------------------------

/// Three-node cluster form-patch survey: begin (FormPatch + RequireAnchor) +
/// per-peer drive + survey -> all three peers succeed with non-empty covworker
/// form-patch coverage entries.
///
/// Form-patch works on already-loaded modules: `begin` ships the instrumented
/// source to `erly_companion:cover_instrument/5` via the per-peer anchor
/// (installed by `RequireAnchor`). No reload is required after begin.
#[test]
fn three_node_form_patch_survey_all_succeed() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // One whole-test countdown shared by every sequential phase.
    let deadline = Instant::now() + OVERALL;
    let remaining = || deadline.saturating_duration_since(Instant::now());

    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    prepare_covworker_debug_info(tmpdir)
        .unwrap_or_else(|e| panic!("prepare_covworker_debug_info failed: {e}"));

    let f1 = match start_cover_node("covcluster3a", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster3b", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster3c", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    // Form-patch instruments already-loaded modules, so the eval's
    // covworker load must be observed before begin runs.
    wait_covworker_loaded(&f1, remaining());
    wait_covworker_loaded(&f2, remaining());
    wait_covworker_loaded(&f3, remaining());

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster3_client");

    let up = drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );
    assert_eq!(
        up.len(),
        3,
        "all three peers must be concurrently up; got {up:?}"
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
    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, remaining())
        .expect("ClusterCoverSession::begin (form-patch)");

    // Drive 3 calls per peer. No reload needed -- begin already instrumented
    // covworker on each peer via cover_instrument.
    drive_covworker_retry(&f1, 3, "covcluster3_drv_f1", remaining());
    drive_covworker_retry(&f2, 3, "covcluster3_drv_f2", remaining());
    drive_covworker_retry(&f3, 3, "covcluster3_drv_f3", remaining());

    let result = session.survey(remaining());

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

    // The end fan-out must itself succeed on all three peers.
    let end = session.end(remaining());
    assert_eq!(
        end.successes.len(),
        3,
        "form-patch: expected 3 end successes; failures={:?} skipped={:?}",
        end.failures,
        end.skipped,
    );
    assert!(end.failures.is_empty());
    assert!(end.skipped.is_empty());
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

    // One whole-test countdown shared by every sequential phase.
    let deadline = Instant::now() + OVERALL;
    let remaining = || deadline.saturating_duration_since(Instant::now());

    let tmp = tempfile::tempdir().expect("owned scratch dir");
    let tmpdir = tmp.path().to_str().expect("UTF-8 temp path");
    prepare_covworker_debug_info(tmpdir)
        .unwrap_or_else(|e| panic!("prepare_covworker_debug_info failed: {e}"));

    let f1 = match start_cover_node("covcluster4a", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f2 = match start_cover_node("covcluster4b", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    let f3 = match start_cover_node("covcluster4c", tmpdir, remaining()) {
        Some(f) => f,
        None => return,
    };
    // Form-patch instruments already-loaded modules, so the eval's
    // covworker load must be observed before begin runs.
    wait_covworker_loaded(&f1, remaining());
    wait_covworker_loaded(&f2, remaining());
    wait_covworker_loaded(&f3, remaining());

    let (mut pool, peer1, peer2, peer3) = make_pool(&f1, &f2, &f3, "covcluster4_client");

    let up = drain_until_peers_up(
        &mut pool,
        &[peer1.clone(), peer2.clone(), peer3.clone()],
        deadline,
    );
    assert_eq!(
        up.len(),
        3,
        "all three peers must be concurrently up; got {up:?}"
    );

    let lc = local_caller("covcluster4_client");
    let config = CoverConfig {
        path: CoverPath::FormPatch,
        mode: CoverageMode::Function,
        anchor_policy: AnchorPolicy::RequireAnchor,
        module_filter: ModuleFilter::Include(vec![a("covworker")]),
        companion_required_for_form_patch: true,
    };

    let mut session = ClusterCoverSession::begin(&mut pool, lc, config, remaining())
        .expect("ClusterCoverSession::begin (form-patch node-down)");

    // Drive 3 calls per peer before the first survey.
    drive_covworker_retry(&f1, 3, "covcluster4_drv_f1", remaining());
    drive_covworker_retry(&f2, 3, "covcluster4_drv_f2", remaining());
    drive_covworker_retry(&f3, 3, "covcluster4_drv_f3", remaining());

    // Initial survey: all three should succeed.
    let r1 = session.survey(remaining());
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

    let r2 = session.survey(remaining());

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

    // The surviving two peers must tear down cleanly and the dropped peer
    // alone must land out: compare identities, not counts.
    let end = session.end(remaining());
    let mut ended: Vec<NodeName> = end.successes.iter().map(|(n, _)| n.clone()).collect();
    ended.sort();
    let mut survivors = vec![peer1.clone(), peer2.clone()];
    survivors.sort();
    assert_eq!(
        ended, survivors,
        "form-patch: expected the surviving peers to end cleanly: \
         failures={:?} skipped={:?}",
        end.failures, end.skipped,
    );
    let mut landed_out: Vec<NodeName> = end
        .failures
        .iter()
        .map(|(n, _)| n.clone())
        .chain(end.skipped.iter().map(|(n, _)| n.clone()))
        .collect();
    landed_out.sort();
    assert_eq!(
        landed_out,
        vec![peer3.clone()],
        "form-patch: expected exactly the dropped peer to land out at end"
    );
}
