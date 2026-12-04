use std::time::Duration;

use std::net::SocketAddr;

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, epmd_available, erl_available, try_with_retry,
};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_dist::tokio::ConnectOptions;
use erly_etf::Term;
use erly_inspect::anchor::tokio::{AsyncAnchorClient, CleanupAction};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);
/// One registered action gives `cleanup_now` a 6 s floor (5 s per action
/// + 1 s dispatch margin); 16 s leaves headroom for fixture load latency.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(16);

/// Serialise real-OTP tests to prevent EPMD port collisions. Each test
/// is its own `#[tokio::test]`, so each builds its own runtime; the
/// static mutex is shared across those separately constructed runtimes.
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

/// Connect to the fixture, retrying up to five times while the peer's
/// distribution listener settles. The returned client has completed the
/// dist handshake only; no application-level readiness probe runs here.
async fn connect_async_client(
    fixture: &OtpFixture,
    short_name: &str,
) -> AsyncAnchorClient<erly_dist::tokio::DistConnection> {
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

    let mut last_error = None;
    for attempt in 1..=5u32 {
        match AsyncAnchorClient::connect(&local_identity, &peer, &cookie, &tokio_opts).await {
            Ok(client) => return client,
            Err(e) => {
                last_error = Some(e);
                // No wait after the final attempt: the panic below carries
                // the failure context.
                if attempt < 5 {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
        }
    }
    panic!(
        "connect_async_client: failed to connect to fixture after 5 attempts; \
         last error: {last_error:?}"
    );
}

fn rand_nanos() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
        & 0xffff
}

/// Probe whether an ETS table named `table_name` exists on the fixture
/// using a fresh blocking connection via the fixture's EPMD port.
///
/// Returns `Ok(true)` when the peer returned table metadata (the proplist
/// shape of an existing table), `Ok(false)` when it returned the atom
/// `undefined` (explicit absence), and `Err` for a transport-side probe
/// failure (connect, send, poll, reply deadline, channel closed). Any
/// other reply shape, including a completed RPC failure term, is evidence
/// of neither presence nor absence and fails the test immediately
/// (panics) with the offending term.
fn ets_table_state(fixture: &OtpFixture, table_name: Atom) -> Result<bool, String> {
    let probe_short = format!("tokanchorprobe{:x}", rand_nanos());
    try_with_retry(
        5,
        Duration::from_millis(300),
        |_: &String| true,
        || {
            let local = fixture.local_identity(&probe_short);
            let peer = fixture.peer_node_name();
            let opts = fixture.connect_options();
            let mut conn = erly_dist::blocking::connect(&local, &peer, fixture.cookie(), &opts)
                .map_err(|e| format!("connect: {e}"))?;
            let local_caller =
                LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
            let mut rpc = Rpc::new(local_caller, false);
            let args = proper_list(vec![Term::Atom(table_name.clone())]);
            let (id, msg) = rpc.call(Atom::known("ets"), Atom::known("info"), args);
            erly_dist::blocking::DistConnection::send(&mut conn, msg)
                .map_err(|e| format!("send: {e}"))?;
            let deadline = std::time::Instant::now() + TIMEOUT;
            loop {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err("ets probe timed out".into());
                }
                let rem = deadline.saturating_duration_since(now);
                let events = erly_dist::blocking::DistConnection::poll(
                    &mut conn,
                    rem.min(Duration::from_millis(200)),
                )
                .map_err(|e| format!("poll: {e}"))?;
                for ev in events {
                    rpc.on_event(ev);
                }
                match rpc.poll(id) {
                    Status::Ready(reply) => {
                        return match &reply {
                            // ets:info/1 returns `undefined` exactly when the
                            // table is absent, and table metadata (a property
                            // list) when it exists.
                            Term::Atom(a) if a.as_str() == "undefined" => Ok(false),
                            Term::List { .. } => Ok(true),
                            other => panic!(
                                "ets:info({table_name:?}) returned {other:?}; expected table metadata or the atom undefined"
                            ),
                        };
                    }
                    Status::Pending => continue,
                    Status::Unknown => return Err("probe NodeDown".into()),
                }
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
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match ets_table_state(fixture, table_name.clone()) {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => panic!("ets probe failed during startup wait: {e}"),
        }
        assert!(
            std::time::Instant::now() < deadline,
            "table {table_name:?} never appeared after fixture startup"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

// ---------------------------------------------------------------------------
// Scenario 1: DeleteEtsTable fires on disconnect
// ---------------------------------------------------------------------------

/// Install an anchor with `DeleteEtsTable`; explicitly close the async
/// client (graceful driver shutdown that closes the dist channel);
/// probe until the table is gone.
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

    let table_name = Atom::known("erly_anchor_tokio_tbl1");

    // Wait for the eval to complete by polling for the table itself: the
    // registered owner name can appear before the spawned owner has
    // created the table.
    wait_for_table(&fixture, &table_name);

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

    // Explicit close: sends the shutdown command, joins the driver task,
    // and closes the TCP connection -> delivers `{nodedown, _}` to the
    // anchor process -> runs `ets:delete`. The shutdown result also
    // witnesses the driver task exiting cleanly.
    let shutdown = client.close().await;
    assert!(
        shutdown.clean,
        "async anchor driver should shut down cleanly"
    );

    // Poll until the table is deleted or the budget expires. A failed
    // probe observation counts neither way; a persistent failure is fatal
    // with its diagnostic.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut table_gone = false;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        match ets_table_state(&fixture, table_name.clone()) {
            Ok(false) => {
                table_gone = true;
                break;
            }
            Ok(true) => {}
            Err(e) => panic!("ets probe failed during cleanup wait: {e}"),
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

    let table_name = Atom::known("erly_anchor_tokio_tbl2");

    // Wait for the eval to complete by polling for the table itself.
    wait_for_table(&fixture, &table_name);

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

    match ets_table_state(&fixture, table_name) {
        Ok(false) => {}
        Ok(true) => panic!("ETS table should be deleted after cleanup_now"),
        Err(e) => panic!("ets probe failed after cleanup_now: {e}"),
    }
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

    let table_name = Atom::known("erly_anchor_tokio_tbl3");

    // Wait for the eval to complete by polling for the table itself.
    wait_for_table(&fixture, &table_name);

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

    match ets_table_state(&fixture, table_name) {
        Ok(true) => {}
        Ok(false) => panic!("ETS table should still exist after dismiss"),
        Err(e) => panic!("ets probe failed after dismiss: {e}"),
    }
}
