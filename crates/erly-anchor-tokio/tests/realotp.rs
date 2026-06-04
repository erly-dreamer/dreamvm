//! Real-OTP integration tests for `erly-anchor-tokio`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-anchor-tokio --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips gracefully.
//!
//! Three scenarios (mirroring `erly-anchor/tests/realotp.rs`):
//! 1. *DeleteEtsTable on disconnect*: install an anchor with
//!    `DeleteEtsTable(some_table)`, drop the async client, reconnect,
//!    assert the table is gone.
//! 2. *Explicit cleanup_now*: install, call cleanup_now, confirm reply.
//! 3. *dismiss keeps state*: install, call dismiss, assert table still
//!    exists.
//!
//! Tests are serialised with a per-process lock to avoid EPMD collisions
//! when the test binary runs them concurrently.

use std::time::Duration;

use std::net::SocketAddr;

use erly_anchor_tokio::{AsyncAnchorClient, CleanupAction};
use erly_erldist_tokio::ConnectOptions;
use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available, try_with_retry};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(16); // 1 action * 5s + 1s

/// Serialise real-OTP tests to prevent EPMD port collisions when all three
/// run in the same tokio runtime concurrently.
static SERIAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------------------
// ETS table names (distinct per scenario)
// ---------------------------------------------------------------------------

const TABLE_OWNER_EVAL1: &str = "Owner = spawn(fun() -> \
        ets:new(erly_anchor_tokio_tbl1, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(erly_anchor_tokio_owner1, Owner), \
     timer:sleep(infinity)";

const TABLE_OWNER_EVAL2: &str = "Owner = spawn(fun() -> \
        ets:new(erly_anchor_tokio_tbl2, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(erly_anchor_tokio_owner2, Owner), \
     timer:sleep(infinity)";

const TABLE_OWNER_EVAL3: &str = "Owner = spawn(fun() -> \
        ets:new(erly_anchor_tokio_tbl3, [named_table, public]), \
        receive stop -> ok end \
     end), \
     register(erly_anchor_tokio_owner3, Owner), \
     timer:sleep(infinity)";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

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

/// Connect to the fixture and return a warmed `AsyncAnchorClient`.
async fn connect_async_client(
    fixture: &OtpFixture,
    short_name: &str,
) -> AsyncAnchorClient<erly_erldist_tokio::DistConnection> {
    // Build a tokio ConnectOptions pointing at the fixture's EPMD port.
    let epmd_addr: SocketAddr = ([127, 0, 0, 1], fixture.epmd_port()).into();
    let tokio_opts = ConnectOptions {
        epmd_address: epmd_addr,
        connect_timeout: Duration::from_secs(10),
        ..Default::default()
    };

    let local_identity = fixture.local_identity(short_name);
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_owned();

    for _ in 0..5u32 {
        match AsyncAnchorClient::connect(&local_identity, &peer, &cookie, &tokio_opts).await {
            Ok(client) => return client,
            Err(e) => {
                let _ = e;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
    panic!("connect_async_client: failed to connect to fixture after 5 attempts");
}

fn rand_nanos() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
        & 0xffff
}

/// Check whether an ETS table named `table_name` exists on the fixture
/// using a fresh blocking connection via the fixture's EPMD port.
fn ets_table_exists(fixture: &OtpFixture, table_name: Atom) -> bool {
    let probe_short = format!("tokanchorprobe{:x}", rand_nanos());
    let reply = try_with_retry(
        5,
        Duration::from_millis(300),
        |_: &String| true,
        || {
            let local = fixture.local_identity(&probe_short);
            let peer = fixture.peer_node_name();
            let opts = fixture.connect_options();
            let mut conn = erly_erldist_blocking::connect(&local, &peer, fixture.cookie(), &opts)
                .map_err(|e| format!("connect: {e}"))?;
            let local_caller =
                LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
            let mut rpc = Rpc::new(local_caller, false);
            let args = proper_list(vec![Term::Atom(table_name.clone())]);
            let (id, msg) = rpc.call(atom("ets"), atom("info"), args);
            erly_erldist_blocking::DistConnection::send(&mut conn, msg)
                .map_err(|e| format!("send: {e}"))?;
            let deadline = std::time::Instant::now() + TIMEOUT;
            loop {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err("ets probe timed out".into());
                }
                let rem = deadline.saturating_duration_since(now);
                let events = erly_erldist_blocking::DistConnection::poll(
                    &mut conn,
                    rem.min(Duration::from_millis(200)),
                )
                .map_err(|e| format!("poll: {e}"))?;
                for ev in &events {
                    rpc.on_event(ev);
                }
                match rpc.poll(id) {
                    Status::Ready(reply) => return Ok(reply),
                    Status::Pending => continue,
                    Status::Unknown => return Err("probe NodeDown".into()),
                }
            }
        },
    )
    .unwrap_or_else(|e| panic!("ets_table_exists probe failed after retries: {e}"));

    !matches!(&reply, Term::Atom(a) if a.as_str() == "undefined")
}

// ---------------------------------------------------------------------------
// Scenario 1: DeleteEtsTable fires on disconnect
// ---------------------------------------------------------------------------

/// Install an anchor with `DeleteEtsTable`; drop the async client (closing
/// the dist channel); reconnect; assert the table is gone.
#[tokio::test(flavor = "multi_thread")]
async fn delete_ets_table_fires_on_async_disconnect() {
    let _guard = SERIAL_LOCK.lock().await;

    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchorasync1").eval(TABLE_OWNER_EVAL1))
    {
        Some(f) => f,
        None => return,
    };

    let table_name = atom("erly_anchor_tokio_tbl1");

    assert!(
        fixture.wait_for_registered_name("erly_anchor_tokio_owner1", Duration::from_secs(10)),
        "eval did not complete"
    );

    assert!(
        ets_table_exists(&fixture, table_name.clone()),
        "table should exist after fixture startup"
    );

    let local_node = fixture.local_identity("anchorasynclocal1").node_name;
    let mut client = connect_async_client(&fixture, "anchorasynclocal1").await;
    client
        .install(
            local_node,
            vec![CleanupAction::DeleteEtsTable(table_name.clone())],
            TIMEOUT,
        )
        .await
        .expect("install anchor");

    // Drop the client: closes the driver task -> closes the TCP connection
    // -> delivers `{nodedown, _}` to the anchor process -> runs `ets:delete`.
    client.close().await;

    // Poll until the table is deleted or the budget expires.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut table_gone = false;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if !ets_table_exists(&fixture, table_name.clone()) {
            table_gone = true;
            break;
        }
    }
    assert!(table_gone, "ETS table should be deleted after disconnect");
}

// ---------------------------------------------------------------------------
// Scenario 2: Explicit cleanup_now
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_now_runs_actions_synchronously() {
    let _guard = SERIAL_LOCK.lock().await;

    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchorasync2").eval(TABLE_OWNER_EVAL2))
    {
        Some(f) => f,
        None => return,
    };

    let table_name = atom("erly_anchor_tokio_tbl2");

    assert!(
        fixture.wait_for_registered_name("erly_anchor_tokio_owner2", Duration::from_secs(10)),
        "eval did not complete"
    );

    let local_node = fixture.local_identity("anchorasynclocal2").node_name;
    let mut client = connect_async_client(&fixture, "anchorasynclocal2").await;
    client
        .install(
            local_node,
            vec![CleanupAction::DeleteEtsTable(table_name.clone())],
            TIMEOUT,
        )
        .await
        .expect("install");

    client
        .cleanup_now(CLEANUP_TIMEOUT)
        .await
        .expect("cleanup_now");

    assert!(
        !ets_table_exists(&fixture, table_name),
        "ETS table should be deleted after cleanup_now"
    );
}

// ---------------------------------------------------------------------------
// Scenario 3: dismiss keeps state
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn dismiss_keeps_table_intact() {
    let _guard = SERIAL_LOCK.lock().await;

    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("anchorasync3").eval(TABLE_OWNER_EVAL3))
    {
        Some(f) => f,
        None => return,
    };

    let table_name = atom("erly_anchor_tokio_tbl3");

    assert!(
        fixture.wait_for_registered_name("erly_anchor_tokio_owner3", Duration::from_secs(10)),
        "eval did not complete"
    );

    let local_node = fixture.local_identity("anchorasynclocal3").node_name;
    let mut client = connect_async_client(&fixture, "anchorasynclocal3").await;
    client
        .install(
            local_node,
            vec![CleanupAction::DeleteEtsTable(table_name.clone())],
            TIMEOUT,
        )
        .await
        .expect("install");

    client.dismiss(TIMEOUT).await.expect("dismiss");

    assert!(
        ets_table_exists(&fixture, table_name),
        "ETS table should still exist after dismiss"
    );
}
