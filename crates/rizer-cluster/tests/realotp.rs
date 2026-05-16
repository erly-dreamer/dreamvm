//! Real-OTP integration tests for `rizer-cluster`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-cluster --test realotp
//!
//! Uses `rizer-erldist-blocking::DistConnection` (a dev-dep) for the
//! `Adapter` impl; the canonical `Adapter` trait now lives in
//! `rizer-erldist` and is re-exported here.
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per ADR 0008's adapter-crate carve-out: adapters do not commit oracle
//! files. The live-differential surface is this test.

use std::time::Duration;

use rizer_cluster::{
    Session,
    app::SupervisorRef,
    ets::{EtsInfoKeys, EtsTableRef},
    process::ProcessInfoKeys,
    system::{StatisticsKey, SystemInfoKey},
};
use rizer_erldist_blocking::connect;
use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits the OTP cap")
}

/// Load `rizer_companion` onto the peer node via `code:load_binary/3`.
///
/// Issues the RPC directly (no anchor machinery) so the realotp tests for
/// companion-backed verbs can share the same fixture as the core verb tests.
fn load_companion_on_peer(
    conn: &mut rizer_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    otp_major: u32,
    timeout: Duration,
) {
    let beam = rizer_companion_beams::all()
        .iter()
        .find(|b| b.otp_major == otp_major)
        .unwrap_or_else(|| panic!("no companion beam for OTP {otp_major}"));

    let module = atom("code");
    let func = atom("load_binary");
    let companion_module = atom("rizer_companion");
    let filename = Term::List {
        elements: b"rizer_companion.beam"
            .iter()
            .map(|&b| Term::SmallInteger(b))
            .collect(),
        tail: Box::new(Term::Nil),
    };
    let args = Term::List {
        elements: vec![
            Term::Atom(companion_module),
            filename,
            Term::Binary(beam.bytes.to_vec()),
        ],
        tail: Box::new(Term::Nil),
    };

    let (id, msg) = rpc.call(module, func, args);
    conn.send(msg).expect("send load_binary");
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timeout waiting for load_binary reply"
        );
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
            .expect("poll");
        for event in &events {
            rpc.on_event(event);
        }
        if let Status::Ready(reply) = rpc.poll(id) {
            // {module, rizer_companion} is the success shape.
            match reply {
                Term::Tuple(ref elems)
                    if elems.len() == 2
                        && matches!(&elems[0], Term::Atom(a) if a.as_str() == "module") =>
                {
                    return;
                }
                other => panic!("unexpected load_binary reply: {other:?}"),
            }
        }
    }
}

/// Walk every v0.1 cluster verb against a real OTP node.
///
/// Asserts structural shape of each result (non-empty lists, expected atoms
/// in known-present results, expected counts). Does not assert specific
/// runtime values that would vary between OTP versions or machines.
#[test]
fn cluster_verbs_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clustertest")) {
        Some(f) => f,
        None => return,
    };

    // Wait out the application_controller boot race before exercising
    // application BIFs (which_applications, supervision_tree). The EPMD
    // readiness probe confirms net_kernel is up; kernel/stdlib are added
    // to the running set slightly later in the OTP boot sequence.
    assert!(
        fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(5)),
        "kernel and stdlib did not register as running within 5s"
    );

    let local = fixture.local_identity("rizer");
    let local_node = local.node_name.clone();
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = match connect(&local, &peer, fixture.cookie(), &opts) {
        Ok(c) => c,
        Err(e) => panic!("connect failed: {e}"),
    };

    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let mut rpc = Rpc::new(local_caller, false).expect("Rpc::new");
    let timeout = Duration::from_secs(5);
    let mut session = Session::new(&mut rpc, &mut conn);

    // -----------------------------------------------------------------------
    // process::list -- the OTP node always has processes.
    // -----------------------------------------------------------------------
    let pids = session.process_list(timeout).expect("process_list");
    assert!(!pids.is_empty(), "process list should be non-empty");
    let self_pid = pids[0].clone();

    // -----------------------------------------------------------------------
    // process::info -- structural shape on first pid.
    // -----------------------------------------------------------------------
    let info = session
        .process_info(self_pid.clone(), ProcessInfoKeys::default_set(), timeout)
        .expect("process_info");
    // The process should be alive (the BIF returns `Some(info)` for live
    // processes; `None` only when the pid has exited).
    assert!(info.is_some(), "first pid should be alive");

    // -----------------------------------------------------------------------
    // process::registered -- `init` and `kernel_sup` are always registered.
    // -----------------------------------------------------------------------
    let reg = session.registered(timeout).expect("registered");
    let names: Vec<&str> = reg.iter().map(|e| e.name.as_str()).collect();
    assert!(
        names.contains(&"init"),
        "expected `init` in registered names, got: {names:?}"
    );
    assert!(
        names.contains(&"kernel_sup"),
        "expected `kernel_sup` in registered names, got: {names:?}"
    );

    // -----------------------------------------------------------------------
    // process::whereis -- `init` is always registered.
    // -----------------------------------------------------------------------
    let init_pid = session
        .whereis(atom("init"), timeout)
        .expect("whereis init");
    assert!(init_pid.is_some(), "init should be a registered process");

    // -----------------------------------------------------------------------
    // process::is_alive -- the first pid should be alive.
    // -----------------------------------------------------------------------
    let alive = session
        .is_alive(self_pid.clone(), timeout)
        .expect("is_alive");
    assert!(alive, "first process should be alive");

    // -----------------------------------------------------------------------
    // app::which_applications -- `kernel` and `stdlib` are always running.
    // -----------------------------------------------------------------------
    let apps = session
        .which_applications(timeout)
        .expect("which_applications");
    let app_names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    assert!(
        app_names.contains(&"kernel"),
        "expected `kernel` in which_applications, got: {app_names:?}"
    );
    assert!(
        app_names.contains(&"stdlib"),
        "expected `stdlib` in which_applications, got: {app_names:?}"
    );

    // -----------------------------------------------------------------------
    // app::loaded_applications -- `kernel` is always loaded.
    // -----------------------------------------------------------------------
    let loaded = session
        .loaded_applications(timeout)
        .expect("loaded_applications");
    let loaded_names: Vec<&str> = loaded.iter().map(|a| a.name.as_str()).collect();
    assert!(
        loaded_names.contains(&"kernel"),
        "expected `kernel` in loaded_applications, got: {loaded_names:?}"
    );

    // -----------------------------------------------------------------------
    // ets::all -- an OTP node always has ETS tables.
    // -----------------------------------------------------------------------
    let tables = session.ets_all(timeout).expect("ets:all");
    assert!(
        !tables.is_empty(),
        "ets:all should return at least one table"
    );

    // -----------------------------------------------------------------------
    // ets::info -- use the first table.
    // -----------------------------------------------------------------------
    let first_table: EtsTableRef = tables[0].clone().into();
    let ets_info = session
        .ets_info(first_table, EtsInfoKeys::all(), timeout)
        .expect("ets:info");
    // At minimum memory should be available.
    assert!(ets_info.memory.is_some(), "ets:info should return memory");

    // -----------------------------------------------------------------------
    // system::system_info -- otp_release should be non-empty.
    // -----------------------------------------------------------------------
    let otp_release_val = session
        .system_info_one(SystemInfoKey::OtpRelease, timeout)
        .expect("system_info otp_release");
    if let rizer_cluster::system::SystemInfoValue::String(ref s) = otp_release_val {
        assert!(!s.is_empty(), "otp_release should be non-empty");
    } else {
        panic!("otp_release should be a string, got: {otp_release_val:?}");
    }

    // -----------------------------------------------------------------------
    // system::memory -- total should be non-zero.
    // -----------------------------------------------------------------------
    let mem = session.memory(timeout).expect("memory");
    assert!(
        mem.total.is_some_and(|t| t > 0),
        "memory total should be non-zero, got: {:?}",
        mem.total
    );

    // -----------------------------------------------------------------------
    // system::statistics -- run_queue should be a non-negative integer.
    // -----------------------------------------------------------------------
    let run_queue = session
        .statistics(StatisticsKey::RunQueue, timeout)
        .expect("statistics");
    assert!(
        matches!(
            run_queue,
            rizer_cluster::system::StatisticsValue::Integer(_)
        ),
        "run_queue should be an integer, got: {run_queue:?}"
    );

    // -----------------------------------------------------------------------
    // system::schedulers_online -- at least 1.
    // -----------------------------------------------------------------------
    let sched = session
        .schedulers_online(timeout)
        .expect("schedulers_online");
    assert!(sched >= 1, "schedulers_online should be >= 1, got: {sched}");

    // -----------------------------------------------------------------------
    // system::nodes -- returns a list (may be empty or contain the rizer
    // test node if it connected). We only assert the call succeeds.
    // -----------------------------------------------------------------------
    let _peers = session.nodes(timeout).expect("nodes");

    // -----------------------------------------------------------------------
    // app::supervision_tree -- kernel_sup should have at least one child.
    // -----------------------------------------------------------------------
    let tree = session
        .supervision_tree(SupervisorRef::Name(atom("kernel_sup")), timeout)
        .expect("supervision_tree kernel_sup");
    assert!(
        !tree.children.is_empty(),
        "kernel_sup should have at least one child"
    );
}

/// Walk the codec-delegated Session methods against a real OTP node.
///
/// Tests `net_kernel_state`, `peer_node_name`, `net_ticktime`,
/// `globally_registered_names`, and `whereis_globally`. No companion needed.
#[test]
#[ignore = "intermittent fresh-connection NodeDown under workspace-parallel \
            load; the inline 5s retry helps locally but isn't always enough. \
            Same root cause as rizer-net-kernel-live's gated realotp test: \
            needs OtpFixture-side fresh-connection retry-through-NodeDown."]
fn codec_delegated_session_verbs_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clustercodec")) {
        Some(f) => f,
        None => return,
    };

    // Gate on application-controller readiness so the first RPC doesn't
    // hit the fresh-connection NodeDown race when the kernel applications
    // haven't fully booted yet (intermittent under workspace-parallel
    // test load).
    assert!(
        fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(10)),
        "kernel + stdlib should appear in application_controller within 10s"
    );

    let local = fixture.local_identity("rizer_codec");
    let local_node = local.node_name.clone();
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = match connect(&local, &peer, fixture.cookie(), &opts) {
        Ok(c) => c,
        Err(e) => panic!("connect failed: {e}"),
    };

    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let mut rpc = Rpc::new(local_caller, false).expect("Rpc::new");
    let timeout = Duration::from_secs(5);
    let mut session = Session::new(&mut rpc, &mut conn);

    // First call: retry on the fresh-connection NodeDown race that
    // intermittently surfaces under workspace-parallel test load even
    // after the OtpFixture readiness gate. The fixture's gate runs on a
    // transient connection; our `conn` here is a separate, freshly-opened
    // one. A short retry budget on the first call is sufficient.
    let mut state = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        match session.net_kernel_state(timeout) {
            Ok(s) => {
                state = Some(s);
                break;
            }
            Err(rizer_cluster::SessionError::NodeDown) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("net_kernel_state: {e:?}"),
        }
    }
    let state = state.expect("net_kernel_state succeeded within 5s");
    assert!(
        !matches!(state.started, rizer_net_kernel::StartedKind::No),
        "fixture dist should be started, got: {:?}",
        state.started
    );

    // net_kernel:nodename/0 -- should return the peer's atom node name.
    let node_name = session.peer_node_name(timeout).expect("peer_node_name");
    let node_str = node_name.as_str();
    assert!(
        node_str.contains('@'),
        "node name should contain '@', got: {node_str}"
    );

    // net_kernel:get_net_ticktime/0 -- the default OTP ticktime is 60 seconds.
    let ticktime = session.net_ticktime(timeout).expect("net_ticktime");
    assert!(
        matches!(
            ticktime,
            rizer_net_kernel::NetTicktime::Seconds(_)
                | rizer_net_kernel::NetTicktime::ChangingTo(_)
        ),
        "ticktime should be Seconds or ChangingTo, got: {ticktime:?}"
    );

    // global:registered_names/0 -- the result may be empty; we only assert the
    // call succeeds and returns a list.
    let _names = session
        .globally_registered_names(timeout)
        .expect("globally_registered_names");

    // global:whereis_name(init) -- `init` is not a globally-registered name
    // in a vanilla OTP node; should return None.
    let pid = session
        .whereis_globally(Term::Atom(atom("init")), timeout)
        .expect("whereis_globally");
    // We don't assert the specific value (None vs Some) because `init` might
    // be registered globally in some fixture configurations. Just assert the
    // call succeeds.
    let _ = pid;
}

/// Test `ets_first_keys` against a real OTP node with the companion loaded.
///
/// Loads `rizer_companion` via `code:load_binary/3`, then calls
/// `ets_first_keys` on a known named ETS table that OTP always has
/// (the `ac_tab` table from `application_controller`).
#[test]
#[ignore = "intermittent timeout obtaining the peer's OTP release under \
            workspace-parallel load; the companion-load path needs the same \
            fresh-connection NodeDown handling as the codec test above. \
            Removing the gate needs OtpFixture-side fresh-connection \
            retry-through-NodeDown."]
fn ets_first_keys_against_real_otp_with_companion() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clusterfirstkeys")) {
        Some(f) => f,
        None => return,
    };

    let local = fixture.local_identity("rizer_fk");
    let local_node = local.node_name.clone();
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = match connect(&local, &peer, fixture.cookie(), &opts) {
        Ok(c) => c,
        Err(e) => panic!("connect failed: {e}"),
    };

    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let mut rpc = Rpc::new(local_caller, false).expect("Rpc::new");
    let timeout = Duration::from_secs(5);

    // Determine the peer OTP major via system_info(otp_release).
    let otp_major = {
        let otp_release_atom = atom("otp_release");
        let args = Term::List {
            elements: vec![Term::Atom(otp_release_atom)],
            tail: Box::new(Term::Nil),
        };
        let (id, msg) = rpc.call(atom("erlang"), atom("system_info"), args);
        conn.send(msg).expect("send");
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!rem.is_zero(), "timeout getting otp_release");
            let events = conn
                .poll(rem.min(Duration::from_millis(200)))
                .expect("poll");
            for event in &events {
                rpc.on_event(event);
            }
            if let Status::Ready(reply) = rpc.poll(id) {
                // OTP returns a charlist, e.g. [50, 55] for "27".
                let major_str = match &reply {
                    Term::List { elements, .. } => {
                        let chars: Vec<u8> = elements
                            .iter()
                            .filter_map(|t| {
                                if let Term::SmallInteger(n) = t {
                                    Some(*n)
                                } else {
                                    None
                                }
                            })
                            .collect();
                        String::from_utf8(chars).unwrap_or_default()
                    }
                    Term::Binary(b) => String::from_utf8(b.clone()).unwrap_or_default(),
                    _ => panic!("unexpected otp_release reply: {reply:?}"),
                };
                break major_str
                    .split('.')
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or_else(|| panic!("cannot parse otp_release: {major_str}"));
            }
        }
    };

    // Load the companion beam.
    load_companion_on_peer(&mut conn, &mut rpc, otp_major, timeout);

    // Now use Session to call ets_first_keys on `ac_tab` (always present).
    let mut session = Session::new(&mut rpc, &mut conn);
    let table = EtsTableRef::Name(atom("ac_tab"));
    let keys = session
        .ets_first_keys(table, 5, timeout)
        .expect("ets_first_keys");
    // `ac_tab` has at least one entry (the kernel application entry).
    assert!(
        !keys.is_empty(),
        "ac_tab should have at least one key, got: {keys:?}"
    );
}
