//! Real-OTP integration tests for `rizer-anchor`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-anchor --test realotp -- --ignored --nocapture
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully via `OtpFixture::start` returning `None`.
//!
//! Two scenarios:
//! 1. *DeleteEtsTable on disconnect*: install an anchor with
//!    `DeleteEtsTable(some_table)`, create the ETS table on the fixture,
//!    drop the consumer's dist connection, reconnect, assert the table
//!    is gone.
//! 2. *Explicit cleanup_now*: install with a cleanup action set, call
//!    `cleanup_now` synchronously, assert the reply confirms.

use std::time::Duration;

use rizer_erldist_blocking::DistConnection;
use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::{Atom, NodeName};

use rizer_anchor::{Anchor, CleanupAction};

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
        ets:new(rizer_anchor_test_tbl, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(rizer_anchor_table_owner, Owner), \
     timer:sleep(infinity)";

const TABLE_OWNER_EVAL2: &str = "Owner = spawn(fun() -> \
        ets:new(rizer_anchor_test_tbl2, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(rizer_anchor_table_owner2, Owner), \
     timer:sleep(infinity)";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// Connect to the fixture and return a `(DistConnection, Rpc)` pair.
fn connect_to_fixture(fixture: &OtpFixture, local_short_name: &str) -> (DistConnection, Rpc) {
    let local = fixture.local_identity(local_short_name);
    let local_node = local.node_name.clone();
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    let conn = rizer_erldist_blocking::connect(&local, &peer, fixture.cookie(), &opts)
        .expect("dist connect");
    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let rpc = Rpc::new(local_caller, false).expect("Rpc::new");
    (conn, rpc)
}

/// Run a single RPC over an existing `DistConnection` / `Rpc` pair and
/// return the reply term. Used for probe calls after reconnect.
fn run_rpc_call(
    conn: &mut DistConnection,
    rpc: &mut Rpc,
    module: Atom,
    function: Atom,
    args: Term,
) -> Term {
    let (pending_id, msg) = rpc.call(module, function, args);
    DistConnection::send(conn, msg).expect("probe send");
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            panic!("probe RPC timed out");
        }
        let remaining = deadline.saturating_duration_since(now);
        let events = DistConnection::poll(conn, remaining.min(Duration::from_millis(200)))
            .expect("probe poll");
        for ev in &events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return reply,
            Status::Pending => continue,
            Status::Unknown => panic!("probe RPC unknown -- connection dropped"),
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

/// Check whether an ETS table named `table_name` exists on the fixture
/// by calling `ets:info(TableName)`. Returns `true` if the table exists
/// (reply is not `undefined`).
///
/// The probe uses a fresh dist connection, distinct from any the test
/// has already opened and dropped. Immediately after the previous
/// connection's teardown the new connect can briefly race with the
/// node's net_kernel cleanup of the old peer entry (Status::Unknown on
/// the first probe RPC). Wrap the probe in a short retry loop so the
/// post-condition check is robust to that transient -- the assertion
/// the test cares about (`exists` vs `not exists`) is a steady-state
/// fact, not a timing claim about the dist channel.
fn ets_table_exists(fixture: &OtpFixture, table_name: Atom) -> bool {
    let probe_short_name = format!("etsprobe{}", rand_suffix());
    let mut last_panic: Option<String> = None;
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (mut conn, mut rpc) = connect_to_fixture(fixture, &probe_short_name);
            let args = proper_list(vec![Term::Atom(table_name.clone())]);
            run_rpc_call(&mut conn, &mut rpc, atom("ets"), atom("info"), args)
        }));
        match result {
            Ok(reply) => return !matches!(&reply, Term::Atom(a) if a.as_str() == "undefined"),
            Err(e) => {
                last_panic = Some(format!("{e:?}"));
            }
        }
    }
    panic!(
        "ets probe failed after 5 attempts; last error: {}",
        last_panic.unwrap_or_else(|| "unknown".into())
    );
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
#[ignore]
fn delete_ets_table_fires_on_disconnect() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchortest1").eval(TABLE_OWNER_EVAL)) {
        Some(f) => f,
        None => return,
    };

    let table_name = atom("rizer_anchor_test_tbl");

    // Give the eval time to create the table (it runs asynchronously at
    // node startup; the node is already registered with epmd so it is
    // alive, but the eval may not have completed yet).
    std::thread::sleep(Duration::from_millis(300));

    assert!(
        ets_table_exists(&fixture, table_name.clone()),
        "table should exist after fixture startup eval"
    );

    // Connect and install the anchor. Retry past transient Rpc(Unknown)
    // during install -- the prior probe's TCP teardown can briefly race
    // with the new connect's handshake on the peer side. Steady-state
    // install is what the crate documents; the test retries past the
    // transient.
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        let (mut conn, mut rpc) = connect_to_fixture(&fixture, "anchorclient1");
        let local_node = NodeName::parse("anchorclient1@127.0.0.1").unwrap();
        match Anchor::install(
            &mut rpc,
            &mut conn,
            local_node,
            vec![CleanupAction::DeleteEtsTable(table_name.clone())],
            TIMEOUT,
        ) {
            Ok(_anchor) => {
                eprintln!(
                    "anchor installed (attempt {}), dropping connection",
                    attempt + 1
                );
                break;
            }
            Err(e) if attempt < 4 => {
                eprintln!("Anchor::install transient (attempt {}): {e}", attempt + 1);
                continue;
            }
            Err(e) => panic!("Anchor::install after 5 attempts: {e}"),
        }
    }

    // Give the peer-side anchor time to detect the disconnect and run cleanup.
    // OTP's monitor_node fires essentially immediately on orderly shutdown;
    // 2 seconds is more than enough on loopback.
    std::thread::sleep(Duration::from_secs(2));

    // Reconnect and check the table is gone.
    assert!(
        !ets_table_exists(&fixture, table_name.clone()),
        "ETS table should be deleted by anchor cleanup on disconnect"
    );
}

// ---------------------------------------------------------------------------
// Scenario 2: Explicit cleanup_now
// ---------------------------------------------------------------------------

/// Install an anchor; call cleanup_now explicitly; assert the reply confirms.
#[test]
#[ignore]
fn explicit_cleanup_now_runs_synchronously() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchortest2").eval(TABLE_OWNER_EVAL2))
    {
        Some(f) => f,
        None => return,
    };

    let table_name = atom("rizer_anchor_test_tbl2");

    // Give the eval time to create the table.
    std::thread::sleep(Duration::from_millis(300));

    assert!(
        ets_table_exists(&fixture, table_name.clone()),
        "table should exist after fixture startup eval"
    );

    // Connect + install + cleanup_now, with install retried past the
    // transient post-probe handshake race (see scenario 1).
    'outer: for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        let (mut conn, mut rpc) = connect_to_fixture(&fixture, "anchorclient2");
        let local_node = NodeName::parse("anchorclient2@127.0.0.1").unwrap();
        match Anchor::install(
            &mut rpc,
            &mut conn,
            local_node,
            vec![CleanupAction::DeleteEtsTable(table_name.clone())],
            TIMEOUT,
        ) {
            Ok(anchor) => {
                eprintln!(
                    "anchor installed (attempt {}), calling cleanup_now",
                    attempt + 1
                );
                anchor.cleanup_now(TIMEOUT).expect("cleanup_now");
                eprintln!("cleanup_now returned Ok(())");
                break 'outer;
            }
            Err(e) if attempt < 4 => {
                eprintln!("Anchor::install transient (attempt {}): {e}", attempt + 1);
                continue;
            }
            Err(e) => panic!("Anchor::install after 5 attempts: {e}"),
        }
    }

    // Give the dist connection time to fully close before reconnecting.
    // A small sleep avoids the transient case where the OTP node is still
    // processing the previous connection's teardown.
    std::thread::sleep(Duration::from_millis(500));

    // The table should be deleted synchronously by cleanup_now.
    assert!(
        !ets_table_exists(&fixture, table_name.clone()),
        "ETS table should be deleted synchronously by cleanup_now"
    );
}
