//! Real-OTP integration tests for `rizer-trace-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-trace-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done: two scenarios:
//! 1. *Happy path + iterate-to-completion*: connect, run a recipe
//!    against `lists:seq/2` with `max_events = 10`, assert the
//!    expected events flow and post-condition trace state is clear
//!    after `Drop`.
//! 2. *Explicit stop mid-session*: connect, start a recipe, consume
//!    a few events, call `stop()`, assert the trace state is clear
//!    within one RPC round-trip.

use std::time::{Duration, Instant};

use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep, try_with_retry};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::Atom;
use rizer_trace_blocking::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
    StopReason, TraceClient, TraceClientError,
};
use rizer_trace_events::TraceEvent;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// `-eval` workload for the spawned node: drive `lists:seq/2` every
/// 20ms so the trace pattern has steady traffic.
const TRACE_WORKLOAD: &str = "spawn(fun Loop() -> _ = lists:seq(1, 5), \
                              timer:sleep(20), Loop() end), timer:sleep(infinity)";

fn start_trace_node() -> Option<OtpFixture> {
    OtpFixture::start(&OtpNodeSpec::new("tracelivetest").eval(TRACE_WORKLOAD))
}

fn connect_to_fixture(fixture: &OtpFixture) -> TraceClient {
    try_connect_to_fixture(fixture).expect("warmed TraceClient within 10s")
}

fn try_connect_to_fixture(fixture: &OtpFixture) -> Result<TraceClient, String> {
    fixture
        .connect_live_with_retry(
            "tlclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| TraceClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.probe() {
                Ok(_) => SentinelStep::Ready,
                Err(TraceClientError::NodeDown { .. })
                | Err(TraceClientError::RpcTimeout { .. })
                | Err(TraceClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
            },
        )
        .ok_or_else(|| "warmed TraceClient within 10s: no value returned".to_string())
}

/// Poll `erlang:whereis(dbg)` at 50ms intervals until the peer reports
/// `undefined` (dbg server gone) or `budget` elapses.
///
/// The post-Drop / post-stop cleanup is an asynchronous RPC: the
/// session's Drop or `stop()` sends a teardown to the peer, but the
/// test asserts against state on the *peer*. A plain immediate assert
/// after Drop races the cleanup RPC; this helper makes the
/// post-condition deterministic.
///
/// Each poll opens a fresh dist connection, issues one
/// `erlang:whereis(dbg)` call, reads the reply, and closes. Fresh
/// connections are important here: when `TraceClient` tears down its dist
/// connection the peer's net_kernel briefly refuses new connections from
/// the same local node name while it processes the nodedown event.
/// Fresh connections let that window pass; a held connection would get
/// caught in it and then be refused on every retry for several seconds.
fn wait_for_dbg_clear(fixture: &OtpFixture, budget: Duration) -> bool {
    use rizer_erldist_blocking::DistConnection;

    let local = fixture.local_identity("tlprobe");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    // Canonical LocalCaller path per ADR 0022 -- the
    // HandshakeIdentity built by `local_identity` always carries a
    // non-zero creation, so this is infallible in practice.
    let local_caller = match LocalCaller::try_from(&local) {
        Ok(lc) => lc,
        Err(_) => return false,
    };

    let deadline = Instant::now() + budget;
    loop {
        // Open a fresh connection for each poll -- see doc comment above.
        let mut conn = match rizer_erldist_blocking::connect(&local, &peer, fixture.cookie(), &opts)
        {
            Ok(c) => c,
            Err(_) => {
                // Connect failed (peer cleaning up); retry after a brief wait.
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let mut rpc = Rpc::new(local_caller.clone(), false);
        let args = Term::List {
            elements: vec![Term::Atom(atom("dbg"))],
            tail: Box::new(Term::Nil),
        };
        let (pending_id, msg) = rpc.call(atom("erlang"), atom("whereis"), args);
        if DistConnection::send(&mut conn, msg).is_err() {
            // Send failed; drop the connection and retry.
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }

        // Drive until reply or per-poll deadline.
        let poll_deadline = std::cmp::min(Instant::now() + Duration::from_secs(5), deadline);
        let result = loop {
            let now = Instant::now();
            if now >= poll_deadline {
                break false; // timeout on this poll; will retry.
            }
            let remaining = poll_deadline - now;
            let events =
                match DistConnection::poll(&mut conn, remaining.min(Duration::from_millis(200))) {
                    Ok(v) => v,
                    Err(_) => break false, // transport error; retry.
                };
            for ev in &events {
                rpc.on_event(ev);
            }
            match rpc.poll(pending_id) {
                Status::Ready(reply) => {
                    // `erlang:whereis/1` returns `undefined` when the dbg
                    // server is gone, or a `Pid` when still alive.
                    break matches!(reply, Term::Atom(ref a) if a.as_str() == "undefined");
                }
                Status::Pending => continue,
                Status::Unknown => break false, // connection disrupted.
            }
        };

        // `conn` drops here -- TCP FIN sent, freeing the connection slot
        // on the peer before the next poll attempt.

        if result {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Scenario 1: iterate to completion. Recipe matches `lists:seq/2`
/// with `max_events = 10`. Asserts events flow and trace state is
/// clear after `Drop`.
///
/// Wrapped in `try_with_retry` per the fixture-with-observation pattern in
/// `docs/stewardship/test-discipline.md`; flaked at least once under
/// workspace-parallel load with the same intermittent-non-localised
/// signature as rizer-node-blocking's wrapped siblings.
#[test]
fn iterate_to_completion_clears_trace_state() {
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let fixture = match start_trace_node() {
                Some(f) => f,
                None => return Ok(()), // toolchain unavailable; skip
            };

            {
                let mut trace_live = try_connect_to_fixture(&fixture)?;
                let recipe = Recipe {
                    patterns: vec![Pattern::Mfa {
                        module: atom("lists"),
                        function: atom("seq"),
                        arity: 2,
                        action: PatternAction::ReturnTrace,
                        scope: PatternScope::Exported,
                    }],
                    processes: ProcessSelector::All,
                    flags: ProcessFlags::default(),
                    limits: Limits {
                        max_events: Some(10),
                        max_duration: Some(Duration::from_secs(15)),
                        read_timeout: Some(Duration::from_secs(2)),
                    },
                };

                let session = trace_live
                    .trace(&recipe)
                    .map_err(|e| format!("trace start: {e:?}"))?;
                let events: Vec<_> = session.collect();
                if !events.iter().all(Result::is_ok) {
                    return Err(format!("expected only Ok events, got: {events:?}"));
                }
                if events.is_empty() {
                    return Err("expected at least one event for lists:seq/2".to_string());
                }
                let saw_seq_call = events.iter().any(|e| match e {
                    Ok(TraceEvent::Trace(msg)) => format!("{:?}", msg.event).contains("Call"),
                    _ => false,
                });
                if !saw_seq_call {
                    return Err("expected a Call event for lists:seq/2".to_string());
                }
            }
            if !wait_for_dbg_clear(&fixture, Duration::from_secs(5)) {
                return Err(
                    "post-condition: dbg:get_tracer/0 should return `undefined` within 5s of Drop"
                        .to_string(),
                );
            }
            Ok(())
        },
    );

    result.expect("all retry attempts failed");
}

/// Scenario 3: RemoteRefused when another dbg:tracer() owner is already
/// running on the target node.
///
/// Pre-starts `dbg:tracer()` on the fixture node via `-eval` before
/// `TraceClient::trace` attempts to claim the tracer slot. The second
/// `dbg:tracer/2` call on the node should return `{error, already_started}`,
/// which surfaces as `TraceClientError::RemoteRefused`.
#[test]
fn trace_returns_remote_refused_when_tracer_already_running() {
    // Boot a node that immediately starts dbg:tracer() so the tracer
    // slot is claimed before we connect.  The sentinel atom `tracer_ready`
    // is registered in the same -eval expression so we can wait for it
    // via `wait_for_registered_name` before attempting the install.
    // OTP runs -eval AFTER net_kernel accepts dist connections, so
    // `connect_live_with_retry`'s probe() does not confirm that -eval
    // has executed; the sentinel closes that gap.
    const PRESTART_EVAL: &str =
        "dbg:tracer(), register(tracer_ready, self()), timer:sleep(infinity)";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("tracerefusetest").eval(PRESTART_EVAL))
    {
        Some(f) => f,
        None => return,
    };

    let mut trace_live = connect_to_fixture(&fixture);

    assert!(
        fixture.wait_for_registered_name("tracer_ready", Duration::from_secs(5)),
        "prestart-eval did not register `tracer_ready` within 5s -- \
         dbg:tracer() never ran"
    );

    let recipe = Recipe {
        patterns: vec![Pattern::Mfa {
            module: atom("lists"),
            function: atom("seq"),
            arity: 2,
            action: PatternAction::Default,
            scope: PatternScope::Exported,
        }],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits {
            max_events: Some(1),
            max_duration: Some(Duration::from_secs(5)),
            read_timeout: Some(Duration::from_secs(2)),
        },
    };

    let result = trace_live.trace(&recipe);
    match result {
        Err(rizer_trace_blocking::TraceClientError::RemoteRefused { call, reason }) => {
            eprintln!("RemoteRefused call: {call:?}");
            eprintln!("RemoteRefused reason: {reason:?}");
            // The scope doc claims the reason contains `already_started`.
            // Verify the shape here so a future reader sees what OTP returns.
            let reason_str = format!("{reason:?}");
            assert!(
                reason_str.contains("already_started"),
                "expected reason to contain `already_started`, got: {reason_str}"
            );
        }
        Ok(_) => {
            panic!("expected Err(TraceClientError::RemoteRefused {{ .. }}), got Ok(_)");
        }
        Err(other) => {
            panic!("expected TraceClientError::RemoteRefused {{ .. }}, got: {other:?}");
        }
    }
}

/// Scenario 2: explicit stop mid-session. Cleanup happens within
/// one RPC round-trip (graceful path).
///
/// Wrapped in `try_with_retry` per the same pattern as
/// `iterate_to_completion_clears_trace_state`.
#[test]
fn explicit_stop_clears_trace_state() {
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let fixture = match start_trace_node() {
                Some(f) => f,
                None => return Ok(()), // toolchain unavailable; skip
            };

            let mut trace_live = try_connect_to_fixture(&fixture)?;
            let recipe = Recipe {
                patterns: vec![Pattern::Mfa {
                    module: atom("lists"),
                    function: atom("seq"),
                    arity: 2,
                    action: PatternAction::Default,
                    scope: PatternScope::Exported,
                }],
                processes: ProcessSelector::All,
                flags: ProcessFlags::default(),
                limits: Limits {
                    max_events: None,
                    max_duration: Some(Duration::from_secs(30)),
                    read_timeout: Some(Duration::from_secs(2)),
                },
            };

            let mut session = trace_live
                .trace(&recipe)
                .map_err(|e| format!("trace start: {e:?}"))?;
            let mut count = 0;
            for _ in 0..3 {
                match session.next_event() {
                    Ok(Some(_)) => count += 1,
                    Ok(None) => {}
                    Err(e) => return Err(format!("read: {e:?}")),
                }
            }
            if count < 1 {
                return Err("expected at least one event before stop".to_string());
            }

            let summary = session
                .stop()
                .map_err(|e| format!("explicit stop: {e:?}"))?;
            if summary.stop_reason != StopReason::UserStop {
                return Err(format!("expected UserStop, got: {:?}", summary.stop_reason));
            }
            if summary.events_seen < 1 {
                return Err(format!(
                    "expected events_seen >= 1, got: {}",
                    summary.events_seen
                ));
            }

            if !wait_for_dbg_clear(&fixture, Duration::from_secs(5)) {
                return Err(
                    "post-condition: dbg:get_tracer/0 should return `undefined` within 5s of stop()"
                        .to_string(),
                );
            }
            drop(trace_live);
            Ok(())
        },
    );

    result.expect("all retry attempts failed");
}
