//! Real-OTP integration tests for `erly-cluster-mutate`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-cluster-mutate --test realotp
//!
//! Exercises the mutating verbs against a real OTP peer and verifies
//! post-mutation state via `erly-cluster` introspection (per the
//! scope doc's test discipline). No oracle file at this layer -- the
//! wire-format truth lives in `erly-rpc` / `erly-erldist`.
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). Self-skips when either is absent.

use std::time::Duration;

use erly_cluster::Session as ClusterSession;
use erly_cluster_mutate::MutateSession;
use erly_cluster_mutate::process::ExitOpts;
use erly_dist::blocking::connect;
use erly_dist::rpc::{LocalCaller, Rpc};
use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// Connection helper
// ---------------------------------------------------------------------------

fn warmed_conn(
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
                let mut session = ClusterSession::new(rpc, conn);
                match session.probe(Duration::from_secs(5)) {
                    Ok(_) => SentinelStep::Ready,
                    Err(erly_cluster::SessionError::NodeDown { .. }) => SentinelStep::Transient,
                    Err(erly_cluster::SessionError::Timeout) => SentinelStep::Transient,
                    Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
                }
            },
        )
        .expect("warmed connection within budget")
}

fn spawn_sleeping_process(conn: &mut erly_dist::blocking::DistConnection, rpc: &mut Rpc) -> Pid {
    let args = Term::List {
        elements: vec![
            Term::Atom(Atom::known("timer")),
            Term::Atom(Atom::known("sleep")),
            Term::List {
                elements: vec![Term::Integer(60_000)],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(Atom::known("erlang"), Atom::known("spawn"), args);
    conn.send(msg).expect("send spawn call");

    loop {
        let events = conn
            .poll(Duration::from_secs(5))
            .expect("poll for spawn reply");
        for event in events {
            rpc.on_event(event);
        }
        match rpc.poll(pending_id) {
            erly_dist::rpc::Status::Ready(reply) => match &reply {
                Term::Pid(pid) => break pid.clone(),
                other => panic!("expected pid from spawn, got {other:?}"),
            },
            erly_dist::rpc::Status::Pending => continue,
            erly_dist::rpc::Status::Unknown => panic!("unknown status on spawn reply"),
        }
    }
}

// ---------------------------------------------------------------------------
// app::start / app::stop via ensure_started
// ---------------------------------------------------------------------------

/// `application:ensure_started(stdlib)` on an OTP node where `stdlib` is
/// already running returns `{error, {already_started, stdlib}}` per OTP's
/// documented behaviour. Our parser maps it to `AppStartResult::AlreadyStarted`.
///
/// This is the safest mutation test: `stdlib` is always running and restarting
/// it with `ensure_started` is a no-op that returns a typed already-started
/// signal.
#[test]
fn ensure_started_stdlib_returns_already_started() {
    let Some(fixture) = OtpFixture::start(&OtpNodeSpec::new("erly_cm_app_test")) else {
        return; // self-skip when erl/epmd absent
    };

    let (mut conn, mut rpc) = warmed_conn(&fixture, "mutate_app_test", Duration::from_secs(10));
    let mut session = MutateSession::new(&mut rpc, &mut conn);

    use erly_cluster_mutate::app::AppStartResult;
    let result = session
        .ensure_started_app(Atom::known("stdlib"), Duration::from_secs(5))
        .expect("ensure_started_app(stdlib)");

    // OTP's ensure_started/1 returns `ok` (maps to Started) when the application
    // is already running -- unlike start/1 which returns {error, {already_started, _}}.
    // Both Started and AlreadyStarted are acceptable here; the important thing is
    // no error is returned.
    assert!(
        matches!(
            result,
            AppStartResult::Started | AppStartResult::AlreadyStarted
        ),
        "ensure_started(stdlib) should succeed; got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// process::exit -- exit a spawned process, then verify it's gone
// ---------------------------------------------------------------------------

/// Spawn a process via `erlang:spawn(fun() -> timer:sleep(60000) end)`,
/// send it `exit(kill)`, then check `erlang:is_process_alive` returns `false`.
#[test]
fn exit_kill_process_then_verify_dead() {
    let Some(fixture) = OtpFixture::start(&OtpNodeSpec::new("erly_cm_exit_test")) else {
        return;
    };

    let (mut conn, mut rpc) = warmed_conn(&fixture, "mutate_proc_test", Duration::from_secs(10));

    let pid = spawn_sleeping_process(&mut conn, &mut rpc);

    // Kill the process.
    let mut session = MutateSession::new(&mut rpc, &mut conn);
    session
        .exit(
            pid.clone(),
            erly_etf::Term::Atom(Atom::known("kill")),
            Duration::from_secs(5),
        )
        .expect("exit(Pid, kill)");

    // Give OTP a moment to process the exit signal.
    std::thread::sleep(Duration::from_millis(100));

    // Verify the process is gone via erly-cluster introspection.
    let mut cluster_session = ClusterSession::new(&mut rpc, &mut conn);
    let alive = cluster_session
        .is_alive(pid, Duration::from_secs(5))
        .expect("is_process_alive");
    assert!(!alive, "process should be dead after exit(kill)");
}

/// OTP accepts the bare `priority` option for `erlang:exit/3` even when the
/// destination is an ordinary pid (where the option has no delivery effect).
#[test]
fn exit_priority_option_matches_otp() {
    let Some(fixture) = OtpFixture::start(&OtpNodeSpec::new("erly_cm_exit_opts_test")) else {
        return;
    };

    let (mut conn, mut rpc) =
        warmed_conn(&fixture, "mutate_exit_opts_test", Duration::from_secs(10));
    let pid = spawn_sleeping_process(&mut conn, &mut rpc);

    let mut session = MutateSession::new(&mut rpc, &mut conn);
    session
        .exit_opts(
            pid.clone(),
            Term::Atom(Atom::known("kill")),
            ExitOpts { priority: true },
            Duration::from_secs(5),
        )
        .expect("exit(Pid, kill, [priority])");

    std::thread::sleep(Duration::from_millis(100));

    let mut cluster_session = ClusterSession::new(&mut rpc, &mut conn);
    let alive = cluster_session
        .is_alive(pid, Duration::from_secs(5))
        .expect("is_process_alive");
    assert!(!alive, "process should be dead after priority exit");
}

// ---------------------------------------------------------------------------
// name::register / name::unregister
// ---------------------------------------------------------------------------

/// Register a unique name for a process, verify it's registered via whereis,
/// then unregister it.
#[test]
fn register_and_unregister_name() {
    let Some(fixture) = OtpFixture::start(&OtpNodeSpec::new("erly_cm_name_test")) else {
        return;
    };

    let (mut conn, mut rpc) = warmed_conn(&fixture, "mutate_name_test", Duration::from_secs(10));

    // Spawn a dedicated process via rpc.call + polling to get a fresh pid
    // that is not already registered under any name.
    let spawn_module = Atom::from_utf8(b"erlang").unwrap();
    let spawn_fn = Atom::from_utf8(b"spawn").unwrap();
    let timer_a = erly_etf::Term::Atom(Atom::from_utf8(b"timer").unwrap());
    let sleep_a = erly_etf::Term::Atom(Atom::from_utf8(b"sleep").unwrap());
    let inner_args = erly_etf::Term::List {
        elements: vec![erly_etf::Term::Integer(30000)],
        tail: Box::new(erly_etf::Term::Nil),
    };
    let spawn_args = erly_etf::Term::List {
        elements: vec![timer_a, sleep_a, inner_args],
        tail: Box::new(erly_etf::Term::Nil),
    };
    let (spawn_id, spawn_msg) = rpc.call(spawn_module, spawn_fn, spawn_args);
    conn.send(spawn_msg).expect("send spawn");

    let fresh_pid = loop {
        let evs = conn.poll(Duration::from_secs(5)).expect("poll spawn");
        for ev in evs {
            rpc.on_event(ev);
        }
        match rpc.poll(spawn_id) {
            erly_dist::rpc::Status::Ready(reply) => match &reply {
                erly_etf::Term::Pid(p) => break p.clone(),
                other => panic!("unexpected spawn reply: {other:?}"),
            },
            erly_dist::rpc::Status::Pending => continue,
            erly_dist::rpc::Status::Unknown => panic!("unknown on spawn"),
        }
    };
    let rex_pid = fresh_pid;

    // Pick a name unlikely to collide.
    let test_name = Atom::known("erly_cluster_mutate_test_name_12345");

    // Unregister just in case a previous run left it registered.
    let mut session = MutateSession::new(&mut rpc, &mut conn);
    let _ = session.unregister(test_name.clone(), Duration::from_secs(2));

    // Register the name.
    session
        .register(test_name.clone(), rex_pid, Duration::from_secs(5))
        .expect("register test name");

    // Verify it's registered.
    let mut cluster_session = ClusterSession::new(&mut rpc, &mut conn);
    let found = cluster_session
        .whereis(test_name.clone(), Duration::from_secs(5))
        .expect("whereis after register");

    assert!(
        found.is_some(),
        "name should be registered after register/2"
    );

    // Unregister.
    let mut session = MutateSession::new(&mut rpc, &mut conn);
    session
        .unregister(test_name.clone(), Duration::from_secs(5))
        .expect("unregister test name");

    // Verify it's gone.
    let mut cluster_session = ClusterSession::new(&mut rpc, &mut conn);
    let gone = cluster_session
        .whereis(test_name, Duration::from_secs(5))
        .expect("whereis after unregister");

    assert!(
        gone.is_none(),
        "name should be unregistered after unregister/1"
    );
}
