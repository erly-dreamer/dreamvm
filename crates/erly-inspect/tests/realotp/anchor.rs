use std::time::Duration;

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, PollStep, SentinelStep, epmd_available, erl_available, poll_until,
    try_with_retry,
};
use erly_dist::blocking::DistConnection;
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use erly_inspect::anchor::{Anchor, CleanupAction};

const TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// ETS table name used across both scenarios (distinct per test)
// ---------------------------------------------------------------------------

// Eval expression that spawns a persistent named process which creates and
// owns an ETS table. The process must stay alive for the table to persist
// across separate RPC connections. Using register/2 so we can verify it
// exists. The `{heir, self(), []}` option makes init (which is the parent
// of all processes) the heir if the owner exits, but that's not needed here
// since we want the owner to live until the anchor fires.
const TABLE_OWNER_EVAL: &str = "Owner = spawn(fun() -> \
        ets:new(erly_anchor_test_tbl, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(erly_anchor_table_owner, Owner), \
     timer:sleep(infinity)";

const TABLE_OWNER_EVAL2: &str = "Owner = spawn(fun() -> \
        ets:new(erly_anchor_test_tbl2, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(erly_anchor_table_owner2, Owner), \
     timer:sleep(infinity)";

// Scenario 3: dismiss does NOT fire actions. The table must still exist
// after dismiss is called.
const TABLE_OWNER_EVAL3: &str = "Owner = spawn(fun() -> \
        ets:new(erly_anchor_test_tbl3, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(erly_anchor_table_owner3, Owner), \
     timer:sleep(infinity)";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Connect to the fixture and return a warmed `(DistConnection, Rpc)` pair.
///
/// Uses the harness retry-through-NodeDown helper with an `erlang:node/0`
/// sentinel so the returned pair has already round-tripped one RPC before
/// any caller-side anchor operations. Readiness requires the sentinel's
/// reply to be the peer's own node name: `erlang:node/0` runs on the peer,
/// so any other completed reply (a remote failure term wrapped in a ready
/// status) is not evidence that the channel works.
fn connect_to_fixture(fixture: &OtpFixture, local_short_name: &str) -> (DistConnection, Rpc) {
    let expected_peer = fixture.peer_node_name();
    fixture
        .connect_live_with_retry(
            local_short_name,
            Duration::from_secs(10),
            |local, peer, cookie, opts| {
                let conn = erly_dist::blocking::connect(local, peer, cookie, opts).ok()?;
                let local_caller =
                    LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
                let rpc = Rpc::new(local_caller, false);
                Some((conn, rpc))
            },
            |(conn, rpc)| {
                let (id, msg) = rpc.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
                if conn.send(msg).is_err() {
                    return SentinelStep::Transient;
                }
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    if rem.is_zero() {
                        return SentinelStep::Transient;
                    }
                    let events = match conn.poll(rem.min(Duration::from_millis(100))) {
                        Ok(evs) => evs,
                        Err(_) => return SentinelStep::Transient,
                    };
                    for ev in events {
                        rpc.on_event(ev);
                    }
                    match rpc.poll(id) {
                        Status::Ready(reply) => match &reply {
                            Term::Atom(a) if a.as_str() == expected_peer.as_str() => {
                                return SentinelStep::Ready;
                            }
                            other => {
                                return SentinelStep::Fatal(format!(
                                    "node sentinel returned {other:?}; expected the peer name {:?}",
                                    expected_peer.as_str()
                                ));
                            }
                        },
                        Status::Pending => continue,
                        Status::Unknown => return SentinelStep::Transient,
                    }
                }
            },
        )
        .expect("warmed (DistConnection, Rpc) within 10s")
}

/// Run a single RPC over an existing `DistConnection` / `Rpc` pair and
/// return the reply term. Used for probe calls after reconnect.
///
/// Returns `Err("...")` for transient failures (channel went down
/// mid-RPC) so callers can retry via `try_with_retry`.
fn run_rpc_call(
    conn: &mut DistConnection,
    rpc: &mut Rpc,
    module: Atom,
    function: Atom,
    args: Term,
) -> Result<Term, String> {
    let (pending_id, msg) = rpc.call(module, function, args);
    DistConnection::send(conn, msg).map_err(|e| format!("probe send: {e}"))?;
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err("probe RPC timed out".into());
        }
        let remaining = deadline.saturating_duration_since(now);
        let events = DistConnection::poll(conn, remaining.min(Duration::from_millis(200)))
            .map_err(|e| format!("probe poll: {e}"))?;
        for ev in events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => continue,
            Status::Unknown => return Err("probe RPC unknown -- connection dropped".into()),
        }
    }
}

/// Build a proper Erlang list from a `Vec<Term>`.
fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Probe whether an ETS table named `table_name` exists on the fixture
/// by calling `ets:info(TableName)`.
///
/// Returns `Ok(true)` when the peer returned table metadata (the proplist
/// shape of an existing table), `Ok(false)` when it returned the atom
/// `undefined` (explicit absence), and `Err` for a transport-side probe
/// failure (connect, send, poll, reply deadline, channel closed). Any
/// other reply shape, including a completed RPC failure term, is evidence
/// of neither presence nor absence and fails the test immediately
/// (panics) with the offending term.
///
/// Wraps connect + probe in `try_with_retry`: immediately after a prior
/// connection's teardown the new connect can briefly race with the
/// node's net_kernel cleanup of the old peer entry, surfacing as
/// `Status::Unknown` on the probe RPC. The harness helper handles the
/// transient classifier + retry budget uniformly across realotp tests.
fn ets_table_state(fixture: &OtpFixture, table_name: Atom) -> Result<bool, String> {
    let probe_short_name = format!("etsprobe{}", rand_suffix());
    try_with_retry(
        5,
        Duration::from_millis(300),
        |_e: &String| true, // transport-side probe errors are transient worth retrying
        || {
            let (mut conn, mut rpc) = connect_to_fixture(fixture, &probe_short_name);
            let reply = run_rpc_call(
                &mut conn,
                &mut rpc,
                Atom::known("ets"),
                Atom::known("info"),
                proper_list(vec![Term::Atom(table_name.clone())]),
            )?;
            match &reply {
                // ets:info/1 returns `undefined` exactly when the table is
                // absent (`lib/stdlib/src/ets.erl`), and table metadata
                // (a property list) when it exists.
                Term::Atom(a) if a.as_str() == "undefined" => Ok(false),
                Term::List { .. } => Ok(true),
                other => panic!(
                    "ets:info({table_name:?}) returned {other:?}; expected table metadata or the atom undefined"
                ),
            }
        },
    )
}

/// Wait for the fixture's table-owning eval to finish.
///
/// Table presence is exactly the state every scenario asserts on, so
/// readiness polls the table itself: the registered owner name can appear
/// before the spawned owner process has executed `ets:new`, which would
/// race a subsequent presence assertion.
fn wait_for_table(fixture: &OtpFixture, table_name: &Atom) {
    poll_until(
        || match ets_table_state(fixture, table_name.clone()) {
            Ok(true) => PollStep::Found(()),
            Ok(false) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("ets probe failed during startup wait: {e}")),
        },
        Duration::from_secs(10),
    )
    .unwrap_or_else(|msg| {
        panic!("table {table_name:?} never appeared after fixture startup: {msg}")
    });
}

/// Probe whether `pid` is alive on the fixture via
/// `erlang:is_process_alive/1`.
///
/// Same fresh-probe-connection + retry discipline as [`ets_table_exists`]:
/// the caller's own connection is torn down by the time it could observe
/// an exit, and a brand-new probe connect can briefly race the peer's
/// net_kernel cleanup of a predecessor connection.
fn peer_process_alive(fixture: &OtpFixture, pid: Pid) -> bool {
    let probe_short_name = format!("aliveprobe{}", rand_suffix());
    let reply = try_with_retry(
        5,
        Duration::from_millis(300),
        |_e: &String| true, // every probe-side error is a transient worth retrying
        || {
            let (mut conn, mut rpc) = connect_to_fixture(fixture, &probe_short_name);
            run_rpc_call(
                &mut conn,
                &mut rpc,
                Atom::known("erlang"),
                Atom::known("is_process_alive"),
                proper_list(vec![Term::Pid(pid.clone())]),
            )
        },
    )
    .unwrap_or_else(|e| panic!("is_process_alive probe failed after retries: {e}"));
    match &reply {
        Term::Atom(a) if a.as_str() == "true" => true,
        Term::Atom(a) if a.as_str() == "false" => false,
        other => panic!("unexpected is_process_alive reply: {other:?}"),
    }
}

/// Tiny per-attempt suffix so each probe uses a distinct local short
/// name and does not collide with a still-being-torn-down predecessor
/// in epmd's registration table.
fn rand_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:x}", nanos & 0xffff)
}

// ---------------------------------------------------------------------------
// Scenario 1: DeleteEtsTable fires on disconnect
// ---------------------------------------------------------------------------

/// Install an anchor with `DeleteEtsTable`; the fixture boots with a
/// persistent process owning the ETS table; drop the consumer's dist
/// connection; reconnect; assert the table is gone.
///
/// The ETS table is created via the `-eval` in the fixture spec so it is
/// owned by a long-lived process (not a transient rex sub-process). The
/// `DeleteEtsTable` cleanup action deletes it when `{nodedown, _}` fires.
#[test]
fn delete_ets_table_fires_on_disconnect() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchortest1").eval(TABLE_OWNER_EVAL)) {
        Some(f) => f,
        None => return,
    };

    let table_name = Atom::known("erly_anchor_test_tbl");

    // Wait for the eval to complete by polling for the table itself: the
    // registered owner name can appear before the spawned owner has created
    // the table, which would race the presence assertion below.
    wait_for_table(&fixture, &table_name);

    // Connect and install the anchor. Retry past transient Rpc(Unknown)
    // during install -- the prior probe's TCP teardown can briefly race
    // with the new connect's handshake on the peer side. Steady-state
    // install is what the crate documents; the test retries past the
    // transient via the shared `try_with_retry` helper.
    try_with_retry(
        5,
        Duration::from_millis(300),
        |e: &erly_inspect::anchor::AnchorError<erly_dist::blocking::DistBlockingError>| {
            matches!(e, erly_inspect::anchor::AnchorError::Rpc(_))
        },
        || {
            let (mut conn, mut rpc) = connect_to_fixture(&fixture, "anchorclient1");
            let local_node = NodeName::parse("anchorclient1@127.0.0.1").unwrap();
            let _anchor = Anchor::install(
                &mut rpc,
                &mut conn,
                local_node,
                vec![CleanupAction::DeleteEtsTable(table_name.clone())],
                TIMEOUT,
            )?;
            // Anchor + conn drop at end of closure: scenario 1 wants
            // the channel to close so the peer-side {nodedown, _}
            // fires and runs the registered cleanup actions.
            Ok(())
        },
    )
    .unwrap_or_else(|e| panic!("Anchor::install after retries: {e}"));
    eprintln!("anchor installed, dropping connection");

    // Wait for the peer-side anchor to detect the disconnect and run cleanup.
    // OTP's monitor_node fires essentially immediately on orderly shutdown, but
    // the fixed 2s sleep raced under workspace-parallel load. Poll until the
    // table is gone (ETS delete is the cleanup action) or the budget expires.
    // A failed probe observation counts neither way; the probe helper's own
    // retry budget absorbs the teardown races, and a persistent failure is
    // fatal with its diagnostic.
    poll_until(
        || match ets_table_state(&fixture, table_name.clone()) {
            Ok(false) => PollStep::Found(()),
            Ok(true) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("ets probe failed during cleanup wait: {e}")),
        },
        Duration::from_secs(10),
    )
    .unwrap_or_else(|msg| panic!("anchor cleanup never fired within budget: {msg}"));

    // Table is gone -- assert the final state for a clear failure message.
    match ets_table_state(&fixture, table_name.clone()) {
        Ok(false) => {}
        Ok(true) => panic!("ETS table should be deleted by anchor cleanup on disconnect"),
        Err(e) => panic!("ets probe failed after cleanup: {e}"),
    }
}

// ---------------------------------------------------------------------------
// Scenario 2: Explicit cleanup_now
// ---------------------------------------------------------------------------

/// Install an anchor; call cleanup_now explicitly; assert the reply confirms.
#[test]
fn explicit_cleanup_now_runs_synchronously() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchortest2").eval(TABLE_OWNER_EVAL2))
    {
        Some(f) => f,
        None => return,
    };

    let table_name = Atom::known("erly_anchor_test_tbl2");

    // Wait for the eval to complete by polling for the table itself.
    wait_for_table(&fixture, &table_name);

    // Connect + install + cleanup_now, with install retried past the
    // transient post-probe handshake race (see scenario 1).
    try_with_retry(
        5,
        Duration::from_millis(300),
        |e: &erly_inspect::anchor::AnchorError<erly_dist::blocking::DistBlockingError>| {
            matches!(e, erly_inspect::anchor::AnchorError::Rpc(_))
        },
        || {
            let (mut conn, mut rpc) = connect_to_fixture(&fixture, "anchorclient2");
            let local_node = NodeName::parse("anchorclient2@127.0.0.1").unwrap();
            let anchor = Anchor::install(
                &mut rpc,
                &mut conn,
                local_node,
                vec![CleanupAction::DeleteEtsTable(table_name.clone())],
                TIMEOUT,
            )?;
            eprintln!("anchor installed, calling cleanup_now");
            anchor.cleanup_now(TIMEOUT)?;
            eprintln!("cleanup_now returned Ok(())");
            // Probe the deletion while the anchor connection is still live
            // (`conn` drops only when this closure returns): observing
            // absence now can only be cleanup_now's work, because the
            // peer-side {nodedown, _} route has not fired yet. This is the
            // synchronous contract the test pins.
            poll_until(
                || match ets_table_state(&fixture, table_name.clone()) {
                    Ok(false) => PollStep::Found(()),
                    Ok(true) => PollStep::Fatal(
                        "cleanup_now was acknowledged but the table is still present \
                         while the anchor connection is live"
                            .to_owned(),
                    ),
                    Err(e) => PollStep::Fatal(format!("ets probe failed after cleanup_now: {e}")),
                },
                Duration::from_secs(5),
            )
            .unwrap_or_else(|msg| panic!("synchronous cleanup postcondition failed: {msg}"));
            Ok(())
        },
    )
    .unwrap_or_else(|e| panic!("Anchor::install + cleanup_now after retries: {e}"));
}

// ---------------------------------------------------------------------------
// Scenario 3: dismiss does NOT run actions
// ---------------------------------------------------------------------------

/// Install an anchor with a `DeleteEtsTable` action; call `dismiss`; observe
/// the peer-side anchor process exit, then assert the table STILL EXISTS:
/// dismiss exits the anchor process without running its actions.
///
/// Contrast with scenario 2 (explicit_cleanup_now_runs_synchronously) which
/// proves the action DOES run when cleanup_now is called. The two scenarios
/// together pin both sides of the dismiss/cleanup_now semantic contract.
#[test]
fn dismiss_does_not_run_actions() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchortest3").eval(TABLE_OWNER_EVAL3))
    {
        Some(f) => f,
        None => return,
    };

    let table_name = Atom::known("erly_anchor_test_tbl3");

    // Wait for the eval to complete by polling for the table itself.
    wait_for_table(&fixture, &table_name);

    // Connect + install + dismiss. Retry past the transient post-probe
    // handshake race (see scenario 1). The peer-side anchor pid is kept so
    // its actual exit can be observed below.
    let anchor_pid = try_with_retry(
        5,
        Duration::from_millis(300),
        |e: &erly_inspect::anchor::AnchorError<erly_dist::blocking::DistBlockingError>| {
            matches!(e, erly_inspect::anchor::AnchorError::Rpc(_))
        },
        || {
            let (mut conn, mut rpc) = connect_to_fixture(&fixture, "anchorclient3");
            let local_node = NodeName::parse("anchorclient3@127.0.0.1").unwrap();
            let anchor = Anchor::install(
                &mut rpc,
                &mut conn,
                local_node,
                vec![CleanupAction::DeleteEtsTable(table_name.clone())],
                TIMEOUT,
            )?;
            let pid = anchor.anchor_pid().clone();
            eprintln!("anchor installed, calling dismiss");
            anchor.dismiss(TIMEOUT)?;
            eprintln!("dismiss returned Ok(())");
            Ok(pid)
        },
    )
    .unwrap_or_else(|e| panic!("Anchor::install + dismiss after retries: {e}"));

    // The dismiss reply is sent from the peer owner's terminal branch, so
    // reply receipt alone does not prove exit: wait until the anchor
    // process is actually gone before probing the table. A still-running
    // owner that later ran its actions must not pass this test.
    poll_until(
        || {
            if peer_process_alive(&fixture, anchor_pid.clone()) {
                PollStep::NotYet
            } else {
                PollStep::Found(())
            }
        },
        Duration::from_secs(10),
    )
    .expect("peer-side anchor process should exit after dismiss");

    // Give the dist connection time to fully close before probing. A small
    // sleep avoids the transient case where the OTP node is still processing
    // the previous connection's teardown.
    std::thread::sleep(Duration::from_millis(500));

    // The table must still exist: dismiss exits the anchor without running
    // the registered actions.
    match ets_table_state(&fixture, table_name.clone()) {
        Ok(true) => {}
        Ok(false) => panic!("ETS table must NOT be deleted by dismiss; actions should not run"),
        Err(e) => panic!("ets probe failed after dismiss: {e}"),
    }
}
