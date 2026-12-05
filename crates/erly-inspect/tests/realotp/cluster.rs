use std::time::Duration;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_dist::blocking::connect;
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_inspect::cluster::{
    Session,
    app::SupervisorRef,
    ets::{EtsInfoKeys, EtsTableId},
    process::ProcessInfoKeys,
    system::{NodeFilter, StatisticsKey, SystemFlag, SystemFlagPrevious, SystemInfoKey},
};
use erly_symbols::{Atom, NodeName};

/// Establish a warmed `(DistConnection, Rpc)` against `fixture` using
/// `Session::probe` as the readiness sentinel.
///
/// Absorbs the fresh-connection `NodeDown` race documented on
/// `Session::probe`: under load, BEAM's `net_kernel` accepts handshakes
/// a beat before the dist control plane is fully stable; the first RPC
/// can see `Status::Unknown`. `connect_live_with_retry` retries the
/// whole `connect + probe` sequence -- `NodeDown` and `Timeout` are
/// retryable, any other probe error is fatal -- until one probe
/// round-trips a `node/0` reply or the budget elapses. The returned
/// pair has therefore completed a single readiness probe; that is a
/// warm-handshake witness, not a stability guarantee for later calls.
///
/// Returns the `(DistConnection, Rpc)` pair ready for `Session::new`.
fn warmed_dist_session(
    fixture: &OtpFixture,
    local_short: &str,
    budget: Duration,
) -> (erly_dist::blocking::DistConnection, Rpc) {
    fixture
        .connect_live_with_retry(
            local_short,
            budget,
            |local, peer, cookie, opts| {
                let conn = connect(local, peer, cookie, opts).ok()?;
                let local_caller =
                    LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
                let rpc = Rpc::new(local_caller, false);
                Some((conn, rpc))
            },
            |(conn, rpc)| {
                let mut session = Session::new(rpc, conn);
                match session.probe(Duration::from_secs(5)) {
                    Ok(_) => SentinelStep::Ready,
                    Err(erly_inspect::cluster::SessionError::NodeDown { .. }) => {
                        SentinelStep::Transient
                    }
                    Err(erly_inspect::cluster::SessionError::Timeout) => SentinelStep::Transient,
                    Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
                }
            },
        )
        .expect("warmed Session within budget")
}

/// Issue one raw RPC call and return the decoded reply term.
///
/// Drives the `(conn, rpc)` pair directly (no codec, no `Session`) so
/// tests can cross-check a decoded result against OTP's own answer.
fn raw_rpc(
    conn: &mut erly_dist::blocking::DistConnection,
    rpc: &mut Rpc,
    module: Atom,
    function: Atom,
    args: Term,
    timeout: Duration,
) -> Term {
    let (id, msg) = rpc.call(module, function, args);
    conn.send(msg).expect("send");
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(!rem.is_zero(), "timeout waiting for raw rpc reply");
        let events = conn
            .poll(rem.min(Duration::from_millis(200)))
            .expect("poll");
        for event in events {
            rpc.on_event(event);
        }
        if let Status::Ready(reply) = rpc.poll(id) {
            return reply;
        }
    }
}

/// Load `erly_companion` onto the peer node via `code:load_binary/3`.
///
/// Issues the RPC directly (no anchor machinery) so the realotp tests for
/// companion-backed verbs can share the same fixture as the core verb tests.
fn load_companion_on_peer(
    conn: &mut erly_dist::blocking::DistConnection,
    rpc: &mut Rpc,
    otp_major: u32,
    timeout: Duration,
) {
    let beam = erly_beam::companion::all()
        .iter()
        .find(|b| b.otp_major == otp_major)
        .unwrap_or_else(|| panic!("no companion beam for OTP {otp_major}"));

    let module = Atom::known("code");
    let func = Atom::known("load_binary");
    let companion_module = Atom::known("erly_companion");
    let filename = Term::List {
        elements: b"erly_companion.beam"
            .iter()
            .map(|&b| Term::SmallInteger(b))
            .collect(),
        tail: Box::new(Term::Nil),
    };
    let args = Term::List {
        elements: vec![
            Term::Atom(companion_module.clone()),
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
        for event in events {
            rpc.on_event(event);
        }
        match rpc.poll(id) {
            Status::Ready(reply) => {
                // {module, erly_companion} is the success shape; the
                // acknowledged module must be the one this helper requested.
                match reply {
                    Term::Tuple(ref elems)
                        if elems.len() == 2
                            && matches!(&elems[0], Term::Atom(a) if a.as_str() == "module")
                            && matches!(&elems[1], Term::Atom(m) if m == &companion_module) =>
                    {
                        return;
                    }
                    other => panic!("unexpected load_binary reply: {other:?}"),
                }
            }
            // Still in flight: keep polling.
            Status::Pending => {}
            // The correlation is gone. For this freshly issued call that
            // means a Closed event retired it (`Rpc::on_disconnect`);
            // re-polling the same id cannot repair it, so report the
            // observed close instead of looping to a generic timeout.
            Status::Unknown => panic!(
                "load_binary correlation retired before the reply arrived \
                 (close reason: {:?})",
                rpc.close_reason()
            ),
        }
    }
}

/// Walk the core cluster verbs against a real OTP node.
///
/// Covers the registered / whereis / process / application / ets / system
/// verbs on a [`Session`]. The remaining wrappers (`application_master`,
/// `application_master_child`, `system_flag`, `nodes_filtered`,
/// `nodes_connected`, `code_all_loaded`, `code_module_status_all`,
/// `code_which`) are exercised by `remaining_session_wrappers_against_real_otp`,
/// and `ets_first_keys` by `ets_first_keys_against_real_otp_with_companion`.
///
/// Asserts structural shape of each result (non-empty lists, expected atoms
/// in known-present results, expected counts). Does not assert specific
/// runtime values that would vary between OTP versions or machines.
#[test]
fn cluster_verbs_against_real_otp() {
    let Some(fixture) = crate::shared_default_fixture() else {
        return;
    };

    // Wait out the application_controller boot race before exercising
    // application BIFs (which_applications, supervision_tree). The EPMD
    // readiness probe confirms net_kernel is up; kernel/stdlib are added
    // to the running set slightly later in the OTP boot sequence.
    assert!(
        fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(5)),
        "kernel and stdlib did not register as running within 5s"
    );

    let client_name = crate::unique_client_name("cluster_verbs");
    let (mut conn, mut rpc) = warmed_dist_session(fixture, &client_name, Duration::from_secs(10));
    let timeout = Duration::from_secs(5);
    let mut session = Session::new(&mut rpc, &mut conn);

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
    // process::whereis -- `init` is always registered. Its pid anchors the
    // lifetime-dependent assertions below: an arbitrary pid from a
    // process listing may exit between listing and the follow-up query,
    // while `init` lives for the node's lifetime.
    // -----------------------------------------------------------------------
    let init_target = session
        .whereis(Atom::known("init"), timeout)
        .expect("whereis init");
    let Some(erly_inspect::cluster::process::WhereisTarget::Pid(init_pid)) = init_target else {
        panic!("init should resolve to a process pid");
    };

    // -----------------------------------------------------------------------
    // process::list -- the OTP node always has processes, and the
    // established `init` pid is among them.
    // -----------------------------------------------------------------------
    let pids = session.process_list(timeout).expect("process_list");
    assert!(!pids.is_empty(), "process list should be non-empty");
    assert!(
        pids.contains(&init_pid),
        "the enumerated process list should contain init"
    );

    // -----------------------------------------------------------------------
    // process::info -- structural shape on the established `init` process.
    // -----------------------------------------------------------------------
    let info = session
        .process_info(init_pid.clone(), ProcessInfoKeys::default_set(), timeout)
        .expect("process_info");
    // The process should be alive (the BIF returns `Some(info)` for live
    // processes; `None` only when the pid has exited).
    assert!(info.is_some(), "init should be alive");

    // -----------------------------------------------------------------------
    // process::is_alive -- the established `init` process should be alive.
    // -----------------------------------------------------------------------
    let alive = session
        .is_alive(init_pid.clone(), timeout)
        .expect("is_alive");
    assert!(alive, "init should be alive");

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
    // ets::all -- an OTP node always has ETS tables, including kernel's
    // named `ac_tab`.
    // -----------------------------------------------------------------------
    let tables = session.ets_all(timeout).expect("ets:all");
    assert!(
        !tables.is_empty(),
        "ets:all should return at least one table"
    );

    // -----------------------------------------------------------------------
    // ets::info -- on `ac_tab`, whose owner (the application controller)
    // lives for the node's lifetime; an arbitrary enumerated table may be
    // owned by a short-lived process and vanish between the two calls.
    // -----------------------------------------------------------------------
    let ac_tab = EtsTableId::Name(Atom::known("ac_tab"));
    assert!(
        tables.contains(&ac_tab),
        "ets:all should include the node-lifetime ac_tab table, got: {tables:?}"
    );
    let ets_info = session
        .ets_info(ac_tab, EtsInfoKeys::all(), timeout)
        .expect("ets:info")
        .expect("ac_tab must still exist");
    // At minimum memory should be available.
    assert!(ets_info.memory.is_some(), "ets:info should return memory");

    // -----------------------------------------------------------------------
    // system::system_info -- otp_release should be non-empty.
    // -----------------------------------------------------------------------
    let otp_release_val = session
        .system_info_one(SystemInfoKey::OtpRelease, timeout)
        .expect("system_info otp_release");
    if let erly_inspect::cluster::system::SystemInfoValue::String(ref s) = otp_release_val {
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
            erly_inspect::cluster::system::StatisticsValue::Integer(_)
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
    // system::nodes -- returns a list (may be empty or contain the erly
    // test node if it connected). We only assert the call succeeds.
    // -----------------------------------------------------------------------
    let _peers = session.nodes(timeout).expect("nodes");

    // -----------------------------------------------------------------------
    // app::supervision_tree -- kernel_sup should have at least one child.
    // -----------------------------------------------------------------------
    let tree = session
        .supervision_tree(SupervisorRef::Name(Atom::known("kernel_sup")), timeout)
        .expect("supervision_tree kernel_sup");
    assert!(
        !tree.children.is_empty(),
        "kernel_sup should have at least one child"
    );
}

/// Cover Session wrapper methods whose sans-io parsers already have unit
/// coverage but still need a live OTP smoke path.
#[test]
fn remaining_session_wrappers_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clusterwrap")) {
        Some(f) => f,
        None => return,
    };

    assert!(
        fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(5)),
        "kernel and stdlib did not register as running within 5s"
    );

    let timeout = Duration::from_secs(5);
    let (mut conn, mut rpc) = warmed_dist_session(&fixture, "erly_wrap", Duration::from_secs(10));
    let mut session = Session::new(&mut rpc, &mut conn);

    let counts = session
        .count_children(SupervisorRef::Name(Atom::known("kernel_sup")), timeout)
        .expect("count_children kernel_sup");
    assert!(
        counts.specs >= counts.active,
        "kernel_sup specs should be >= active children: {counts:?}"
    );
    assert!(
        counts.supervisors + counts.workers <= counts.specs,
        "kernel_sup worker/supervisor counts should fit specs: {counts:?}"
    );

    let master = session
        .application_master(Atom::known("kernel"), timeout)
        .expect("application_master kernel")
        .expect("kernel application should have a master");
    let root = session
        .application_master_child(master, timeout)
        .expect("application_master_child kernel")
        .expect("kernel application master should report a root supervisor");
    // `application_master:get_child/1` returns the application's topmost
    // supervisor (lib/kernel/src/application_master.erl), which for the
    // kernel application is the registered `kernel_sup`: the two queries
    // must agree on its identity.
    let kernel_sup_target = session
        .whereis(Atom::known("kernel_sup"), timeout)
        .expect("whereis kernel_sup")
        .expect("kernel_sup should be registered");
    let erly_inspect::cluster::process::WhereisTarget::Pid(kernel_sup_pid) = kernel_sup_target
    else {
        panic!("kernel_sup should resolve to a process pid");
    };
    assert_eq!(
        root, kernel_sup_pid,
        "kernel application master child should be the registered kernel_sup"
    );

    let info = session
        .system_info(
            &[SystemInfoKey::OtpRelease, SystemInfoKey::SchedulersOnline],
            timeout,
        )
        .expect("system_info multi-key wrapper");
    assert!(
        info.otp_release.as_ref().is_some_and(|s| !s.is_empty()),
        "otp_release should be populated: {info:?}"
    );
    assert!(
        info.schedulers_online.is_some_and(|n| n >= 1),
        "schedulers_online should be populated: {info:?}"
    );

    let previous = session
        .system_flag(SystemFlag::SchedulerWallTime(true), timeout)
        .expect("system_flag scheduler_wall_time");
    // OTP models scheduler_wall_time as a node-global switch held up by
    // per-process counters (`erlang.erl::system_flag(scheduler_wall_time,
    // boolean())` at OTP 29.1.2): enabling from a remote one-shot rpc
    // worker keeps the measurements on only while that worker lives, so a
    // cross-call `statistics(scheduler_wall_time)` activity sample is
    // unreliable by construction and the assertion stays scoped to the
    // returned values.
    let previous_bool = match previous {
        SystemFlagPrevious::Boolean(value) => value,
        other => panic!("scheduler_wall_time previous value should be Boolean, got {other:?}"),
    };
    let restored = session
        .system_flag(SystemFlag::SchedulerWallTime(previous_bool), timeout)
        .expect("restore scheduler_wall_time");
    assert!(
        matches!(restored, SystemFlagPrevious::Boolean(_)),
        "scheduler_wall_time restore should report the node-global state as a \
         Boolean, got {restored:?}"
    );

    // The client connects as a hidden node (no `DFLAG_PUBLISHED`), so the
    // peer's visible set must exclude it while its connected set includes it.
    let visible = session
        .nodes_filtered(NodeFilter::Visible, timeout)
        .expect("nodes_filtered visible");
    let connected = session.nodes_connected(timeout).expect("nodes_connected");
    let local = NodeName::parse("erly_wrap@127.0.0.1").expect("local node name");
    assert!(
        !visible.iter().any(|n| n == &local),
        "a hidden client must not appear in the peer's visible set, got: {visible:?}"
    );
    assert!(
        connected.iter().any(|n| n == &local),
        "the peer must report the established dist connection, got: {connected:?}"
    );

    let loaded = session.code_all_loaded(timeout).expect("code_all_loaded");
    assert!(
        loaded.iter().any(|entry| entry.module.as_str() == "erlang"),
        "code:all_loaded should include preloaded erlang module"
    );

    let statuses = session
        .code_module_status_all(timeout)
        .expect("code_module_status_all");
    // OTP reports preloaded modules as `loaded` regardless of disk state
    // (`code:module_status/1`, `{file, preloaded} -> loaded`). Ignoring the
    // status would accept any value, including `modified`.
    assert!(
        statuses
            .iter()
            .any(|(module, status)| module.as_str() == "erlang"
                && matches!(status, erly_inspect::cluster::code::ModuleStatus::Loaded)),
        "code:module_status/0 should report preloaded erlang as Loaded, got: {statuses:?}"
    );

    // `erlang` is a preloaded module, so `code:which(erlang)` returns the
    // `preloaded` atom, which decodes to `Some(ModuleSource::Preloaded)`.
    let which_erlang = session
        .code_which(erly_symbols::Atom::known("erlang"), timeout)
        .expect("code_which(erlang)");
    assert_eq!(
        which_erlang,
        Some(erly_inspect::cluster::code::ModuleSource::Preloaded),
        "code:which(erlang) should report the preloaded source"
    );

    // A module that is not on the peer's code path returns `non_existing`,
    // which decodes to `None`.
    let which_missing = session
        .code_which(
            erly_symbols::Atom::known("erly_no_such_module_xyz"),
            timeout,
        )
        .expect("code_which(missing)");
    assert!(
        which_missing.is_none(),
        "code:which of an absent module should be None"
    );
}

/// Walk the codec-delegated Session methods against a real OTP node.
///
/// Tests `net_kernel_state`, `peer_node_name`, `net_ticktime`,
/// `globally_registered_names`, and `whereis_globally`. No companion needed.
#[test]
fn codec_delegated_session_verbs_against_real_otp() {
    let Some(fixture) = crate::shared_default_fixture() else {
        return;
    };

    let timeout = Duration::from_secs(5);
    let client_name = crate::unique_client_name("cluster_codec");
    let (mut conn, mut rpc) = warmed_dist_session(fixture, &client_name, Duration::from_secs(10));
    let mut session = Session::new(&mut rpc, &mut conn);

    let state = session.net_kernel_state(timeout).expect("net_kernel_state");
    assert!(
        !matches!(state.started, erly_inspect::net_kernel::StartedKind::No),
        "fixture dist should be started, got: {:?}",
        state.started
    );

    // net_kernel:nodename/0 should return the peer's atom node name,
    // matching the fixture's identity.
    let node_name = session.peer_node_name(timeout).expect("peer_node_name");
    let node_atom = match node_name {
        erly_inspect::net_kernel::NodenameOutcome::Named(a) => a,
        erly_inspect::net_kernel::NodenameOutcome::Ignored => {
            panic!("peer_node_name returned Ignored for a running fixture node")
        }
    };
    let node_str = node_atom.as_str();
    assert_eq!(
        node_str,
        fixture.peer_node_name().as_str(),
        "peer_node_name should match the fixture peer identity, got: {node_str}"
    );

    // net_kernel:get_net_ticktime/0: 60 seconds on a fresh node unless a
    // `set_net_ticktime` transition is in flight. The assertion accepts
    // either the settled value or an in-flight transition without pinning
    // the exact default.
    let ticktime = session.net_ticktime(timeout).expect("net_ticktime");
    assert!(
        matches!(
            ticktime,
            erly_inspect::net_kernel::NetTicktime::Seconds(_)
                | erly_inspect::net_kernel::NetTicktime::ChangingTo(_)
        ),
        "ticktime should be Seconds or ChangingTo, got: {ticktime:?}"
    );

    // global:registered_names/0 -- the result may be empty; we only assert the
    // call succeeds and returns a list.
    let _names = session
        .globally_registered_names(timeout)
        .expect("globally_registered_names");

    // global:whereis_name(init): `init` is locally registered but not a
    // globally-registered name in a vanilla OTP node, so the resolution is
    // `undefined` -> None.
    let pid = session
        .whereis_globally(Term::Atom(Atom::known("init")), timeout)
        .expect("whereis_globally");
    assert!(
        pid.is_none(),
        "global:whereis_name(init) should be undefined on a vanilla node, got: {pid:?}"
    );
}

/// Test `ets_first_keys` against a real OTP node with the companion loaded.
///
/// Loads `erly_companion` via `code:load_binary/3`, then calls
/// `ets_first_keys` on a known named ETS table that OTP always has
/// (the `ac_tab` table from `application_controller`).
#[test]
fn ets_first_keys_against_real_otp_with_companion() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clusterfirstkeys")) {
        Some(f) => f,
        None => return,
    };

    let timeout = Duration::from_secs(5);
    let (mut conn, mut rpc) = warmed_dist_session(&fixture, "erly_fk", Duration::from_secs(10));

    // Determine the peer OTP major via system_info(otp_release).
    let otp_major = {
        let otp_release_atom = Atom::known("otp_release");
        let args = Term::List {
            elements: vec![Term::Atom(otp_release_atom)],
            tail: Box::new(Term::Nil),
        };
        let (id, msg) = rpc.call(Atom::known("erlang"), Atom::known("system_info"), args);
        conn.send(msg).expect("send");
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!rem.is_zero(), "timeout getting otp_release");
            let events = conn
                .poll(rem.min(Duration::from_millis(200)))
                .expect("poll");
            for event in events {
                rpc.on_event(event);
            }
            if let Status::Ready(reply) = rpc.poll(id) {
                // OTP returns a charlist, e.g. [50, 55] for "27". The whole
                // list representation must be a proper charlist before it is
                // parsed: a non-Nil tail or a non-integer element is a wire
                // surprise, not silently filtered text.
                let major_str = match &reply {
                    Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                        let chars: Vec<u8> = elements
                            .iter()
                            .map(|t| match t {
                                Term::SmallInteger(n) => *n,
                                other => {
                                    panic!("unexpected element in otp_release charlist: {other:?}")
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
    let table = EtsTableId::Name(Atom::known("ac_tab"));
    let keys = session
        .ets_first_keys(table, 5, timeout)
        .expect("ets_first_keys");
    // `ac_tab` has at least one entry (the kernel application entry), the
    // bounded sample never exceeds the requested limit, and OTP's
    // `$end_of_table` traversal sentinel never leaks into the keys.
    assert!(
        !keys.is_empty(),
        "ac_tab should have at least one key, got: {keys:?}"
    );
    assert!(
        keys.len() <= 5,
        "ets_first_keys(5) must not return more than the requested bound, got: {keys:?}"
    );
    assert!(
        !keys
            .iter()
            .any(|k| matches!(k, Term::Atom(a) if a.as_str() == "$end_of_table")),
        "the $end_of_table sentinel must not surface as a key, got: {keys:?}"
    );
}

/// Test the ETS fixation verbs (`ets_fixed` / `ets_fixation`) against real OTP.
///
/// A single `rpc:call` cannot leave a table fixed -- the `rex` worker that runs
/// the call dies immediately and releases the fixation. So the fixation must be
/// held by a persistent peer process: the boot `-eval` spawns a holder that
/// creates a public named table, fixes it with `ets:safe_fixtable/2`, registers
/// itself, and blocks. This differentially validates the
/// `{FixationTime, [{Pid, RefCount}]}` wire shape that the unit tests can only
/// assert against our reading of the OTP docs.
#[test]
fn ets_fixation_against_real_otp() {
    // Holder: create a public named table, fix it, register, block forever.
    // `register` runs after `safe_fixtable`, so the registered name is a
    // readiness signal that the table exists and is fixed.
    let eval = "spawn(fun() -> ets:new(erly_fix_tab, [named_table, public]), \
                ets:safe_fixtable(erly_fix_tab, true), \
                register(erly_fix_holder, self()), receive _ -> ok end end), \
                timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clusterfix").eval(eval)) {
        Some(f) => f,
        None => return,
    };

    assert!(
        fixture.wait_for_registered_name("erly_fix_holder", Duration::from_secs(10)),
        "holder process did not register (table not fixed) within 10s"
    );

    let timeout = Duration::from_secs(5);
    let (mut conn, mut rpc) = warmed_dist_session(&fixture, "erly_fix", Duration::from_secs(10));
    let mut session = Session::new(&mut rpc, &mut conn);

    // The fixed table: ets_fixed -> true, ets_fixation -> Fixed with one holder.
    let fixed_tab = EtsTableId::Name(Atom::known("erly_fix_tab"));
    let fixed = session
        .ets_fixed(fixed_tab.clone(), timeout)
        .expect("ets_fixed");
    assert_eq!(fixed, Some(true), "erly_fix_tab should be fixed");

    // The holder's identity is independently known from its registered
    // name, so the fixation entry must be that exact process.
    let holder = session
        .whereis(Atom::known("erly_fix_holder"), timeout)
        .expect("whereis erly_fix_holder");
    let Some(erly_inspect::cluster::process::WhereisTarget::Pid(holder_pid)) = holder else {
        panic!("erly_fix_holder should resolve to a pid, got {holder:?}");
    };

    let fixation = session
        .ets_fixation(fixed_tab, timeout)
        .expect("ets_fixation");
    match fixation {
        Some(erly_inspect::cluster::ets::EtsFixation::Fixed { holders, .. }) => {
            assert_eq!(holders.len(), 1, "exactly one holder, got: {holders:?}");
            assert_eq!(
                holders[0].0, holder_pid,
                "the holder must be the registered erly_fix_holder process, got: {holders:?}"
            );
            assert!(
                holders[0].1 >= 1,
                "refcount should be >= 1, got: {holders:?}"
            );
        }
        other => panic!("expected Fixed with one holder, got {other:?}"),
    }

    // An unfixed table (`ac_tab` is always present, never fixed): false /
    // NotFixed.
    let ac_tab = EtsTableId::Name(Atom::known("ac_tab"));
    assert_eq!(
        session
            .ets_fixed(ac_tab.clone(), timeout)
            .expect("ets_fixed"),
        Some(false),
        "ac_tab should not be fixed"
    );
    assert_eq!(
        session.ets_fixation(ac_tab, timeout).expect("ets_fixation"),
        Some(erly_inspect::cluster::ets::EtsFixation::NotFixed)
    );

    // A non-existent table returns `undefined` -> None for both verbs.
    let gone = EtsTableId::Name(Atom::known("erly_no_such_table"));
    assert_eq!(
        session.ets_fixed(gone.clone(), timeout).expect("ets_fixed"),
        None,
        "missing table -> None"
    );
    assert_eq!(
        session.ets_fixation(gone, timeout).expect("ets_fixation"),
        None,
        "missing table -> None"
    );
}

/// `erlang:whereis/1` on a name registered to a `port()` returns the port,
/// not a pid (`erts/preloaded/src/erlang.erl` whereis/1 spec:
/// `pid() | port() | undefined`). The parser must surface
/// `WhereisTarget::Port`, not `UnexpectedShape`.
#[test]
fn whereis_resolves_a_registered_port() {
    use erly_inspect::cluster::process::WhereisTarget;

    // Open a `gen_tcp:listen` socket on an ephemeral port, register the
    // resulting port under a known name, and block forever so the holder
    // (and its registered port) outlive the harness probe. `inet_backend,
    // inet` is pinned: the alternative `socket` backend returns a term
    // (`gen_tcp_socket.erl`'s `{'$inet', gen_tcp_socket, _}` wrapper) that
    // `register/2` rejects as badarg, so only the inet backend produces a
    // registered listener port.
    let eval = "spawn(fun() -> {ok, ListenPort} = gen_tcp:listen(0, [{inet_backend, inet}, {ip, {127,0,0,1}}]), \
                erlang:register(erly_whereis_port, ListenPort), \
                register(erly_whereis_port_holder, self()), \
                receive _ -> ok end end), \
                timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("clusterwhereisport").eval(eval)) {
        Some(f) => f,
        None => return,
    };

    assert!(
        fixture.wait_for_registered_name("erly_whereis_port_holder", Duration::from_secs(10)),
        "port-holder did not register within 10s"
    );

    let timeout = Duration::from_secs(5);
    let (mut conn, mut rpc) = warmed_dist_session(&fixture, "erly_wp", Duration::from_secs(10));
    let mut session = Session::new(&mut rpc, &mut conn);

    let target = session
        .whereis(Atom::known("erly_whereis_port"), timeout)
        .expect("whereis registered port");
    let Some(WhereisTarget::Port(port)) = target else {
        panic!("expected WhereisTarget::Port, got {target:?}");
    };

    // Identity check: feed the decoded port back to OTP and confirm it is
    // the port registered under the fixture's name. The single-item form
    // `erlang:port_info/2` returns the `{Item, Info}` tuple
    // (`erts/preloaded/src/erlang.erl` `port_info/2` spec).
    let mut reply = raw_rpc(
        &mut conn,
        &mut rpc,
        Atom::known("erlang"),
        Atom::known("port_info"),
        Term::List {
            elements: vec![Term::Port(port), Term::Atom(Atom::known("registered_name"))],
            tail: Box::new(Term::Nil),
        },
        timeout,
    );
    let fields = match &mut reply {
        Term::Tuple(fields) if fields.len() == 2 => fields,
        other => panic!("expected a port_info property tuple, got: {other:?}"),
    };
    assert!(
        matches!(&fields[0], Term::Atom(a) if a.as_str() == "registered_name"),
        "expected a registered_name property, got: {fields:?}"
    );
    assert!(
        matches!(&fields[1], Term::Atom(a) if a.as_str() == "erly_whereis_port"),
        "the resolved port must be registered as erly_whereis_port, got: {fields:?}"
    );
}

// Coverage boundary: `supervision_tree` for a `simple_one_for_one`
// supervisor (which reports `dynamic` child modules) is pinned against the
// exact ETF shape OTP emits by the unit test
// `supervision_tree_simple_one_for_one_dynamic_modules`. A realotp variant
// would need a peer-side callback fixture (shipping a per-OTP-major beam
// or driving a sturdy callback module from `-eval`) and is a separate
// piece of work.
