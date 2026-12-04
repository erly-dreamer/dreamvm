use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{
    OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available, try_with_retry,
};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_inspect::trace::blocking::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
    StopReason, TraceClient, TraceClientError,
};
use erly_symbols::Atom;
use erly_trace::events::TraceEvent;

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
    // The retry harness collapses connect failures to `None`, so keep the
    // last connect cause here to make a terminal warmup failure diagnosable.
    let last_connect_error = std::cell::RefCell::new(None::<String>);
    let warmed = fixture.connect_live_with_retry(
        "tlclient",
        Duration::from_secs(10),
        |local, peer, cookie, opts| match TraceClient::connect(local, peer, cookie, opts) {
            Ok(client) => Some(client),
            Err(e) => {
                *last_connect_error.borrow_mut() = Some(format!("{e:?}"));
                None
            }
        },
        |live| match live.probe() {
            Ok(_) => SentinelStep::Ready,
            Err(TraceClientError::NodeDown { .. }) | Err(TraceClientError::RpcTimeout { .. }) => {
                SentinelStep::Transient
            }
            Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
        },
    );
    warmed.ok_or_else(|| {
        format!(
            "warmed TraceClient within 10s: no value returned (last connect error: {:?})",
            last_connect_error.borrow()
        )
    })
}

/// Poll `erlang:whereis(dbg)` at 50ms intervals until the peer reports
/// `undefined` (dbg server gone) or `budget` elapses. The budget is a
/// cutoff for starting probes and for reply polling, not a hard bound on
/// one attempt: the EPMD lookup has its own timers and each handshake
/// read and write gets the configured connect timeout, so a single
/// attempt can outlast the budget.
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
    use erly_dist::blocking::DistConnection;

    let local = fixture.local_identity("tlprobe");
    let peer = fixture.peer_node_name();
    // Canonical LocalCaller path per ADR 0022 -- the
    // HandshakeIdentity built by `local_identity` always carries a
    // non-zero creation, so this is infallible in practice.
    let local_caller = match LocalCaller::try_from(&local) {
        Ok(lc) => lc,
        Err(_) => return false,
    };
    // Distinguish "observed a still-registered dbg server" from "never got
    // a usable observation": the deadline diagnostic prints the last
    // observation outcome so a probe-infrastructure failure is not read
    // as evidence that dbg is still up.
    let mut last_detail = String::from("no observation completed");
    let deadline = Instant::now() + budget;
    loop {
        if Instant::now() >= deadline {
            eprintln!("wait_for_dbg_clear: budget expired; last detail: {last_detail}");
            return false;
        }
        // Tighten the distribution connect timeout to the remaining budget.
        // The budget is a cutoff for starting probes and for reply polling:
        // the EPMD lookup has its own timers and each handshake read and
        // write gets this timeout, so a single attempt can outlast it.
        let mut opts = fixture.connect_options();
        opts.connect_timeout = deadline.saturating_duration_since(Instant::now());
        // Open a fresh connection for each poll -- see doc comment above.
        let mut conn = match erly_dist::blocking::connect(&local, &peer, fixture.cookie(), &opts) {
            Ok(c) => c,
            Err(e) => {
                // Connect failed (peer cleaning up); retry after a brief wait.
                last_detail = format!("dist connect failed: {e}");
                if Instant::now() >= deadline {
                    eprintln!("wait_for_dbg_clear: budget expired; last detail: {last_detail}");
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let mut rpc = Rpc::new(local_caller.clone(), false);
        let args = Term::List {
            elements: vec![Term::Atom(Atom::known("dbg"))],
            tail: Box::new(Term::Nil),
        };
        let (pending_id, msg) = rpc.call(Atom::known("erlang"), Atom::known("whereis"), args);
        if let Err(e) = DistConnection::send(&mut conn, msg) {
            // Send failed; drop the connection and retry.
            last_detail = format!("whereis send failed: {e}");
            if Instant::now() >= deadline {
                eprintln!("wait_for_dbg_clear: budget expired; last detail: {last_detail}");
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
                last_detail = format!("reply poll timed out at {now:?}");
                break false; // timeout on this poll; will retry.
            }
            let remaining = poll_deadline - now;
            let events =
                match DistConnection::poll(&mut conn, remaining.min(Duration::from_millis(200))) {
                    Ok(v) => v,
                    Err(e) => {
                        last_detail = format!("transport poll failed: {e}");
                        break false; // transport error; retry.
                    }
                };
            for ev in events {
                rpc.on_event(ev);
            }
            match rpc.poll(pending_id) {
                Status::Ready(reply) => {
                    // `erlang:whereis/1` returns `undefined` when the dbg
                    // server is gone, or a `Pid` when still alive. Any
                    // other shape (e.g. `{badrpc, _}`) is an observation
                    // failure, not evidence either way.
                    let cleared = match &reply {
                        Term::Atom(a) if a.as_str() == "undefined" => {
                            last_detail = "whereis(dbg) observed undefined".to_owned();
                            true
                        }
                        Term::Pid(pid) => {
                            last_detail = format!("whereis(dbg) still registered: {pid:?}");
                            false
                        }
                        other => {
                            last_detail = format!("unexpected whereis reply: {other:?}");
                            false
                        }
                    };
                    break cleared;
                }
                Status::Pending => continue,
                Status::Unknown => {
                    last_detail = "connection disrupted (Status::Unknown)".to_owned();
                    break false; // connection disrupted.
                }
            }
        };

        // `conn` drops here -- TCP FIN sent, freeing the connection slot
        // on the peer before the next poll attempt.

        if result {
            return true;
        }
        if Instant::now() >= deadline {
            eprintln!("wait_for_dbg_clear: budget expired; last detail: {last_detail}");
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
/// `CONTRIBUTING.md` test discipline; flaked at least once under
/// workspace-parallel load with the same intermittent-non-localised
/// signature as erly-node-blocking's wrapped siblings.
#[test]
fn iterate_to_completion_clears_trace_state() {
    // The toolchain-absence skip happens once, up front. A fixture start
    // that fails inside the retry loop is a failed attempt and must stay
    // one: treating it as a skip would let a real regression turn into a
    // green run on a later attempt.
    if !erl_available() || !epmd_available() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let fixture = start_trace_node().ok_or_else(|| {
                "trace fixture failed to start (not a toolchain-absence skip)".to_string()
            })?;

            {
                let mut trace_live = try_connect_to_fixture(&fixture)?;
                let recipe = Recipe {
                    patterns: vec![Pattern::Mfa {
                        module: Atom::known("lists"),
                        function: Atom::known("seq"),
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
                    Ok(TraceEvent::Trace(msg)) => matches!(
                        &msg.event,
                        erly_trace::events::TraceEventKind::Call { mfa, .. }
                            if mfa.module.as_str() == "lists"
                                && mfa.function.as_str() == "seq"
                                && mfa.arity == 2
                    ),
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
            module: Atom::known("lists"),
            function: Atom::known("seq"),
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
        Err(erly_inspect::trace::blocking::TraceClientError::RemoteRefused { call, reason }) => {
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
    // The toolchain-absence skip happens once, up front. A fixture start
    // that fails inside the retry loop is a failed attempt and must stay
    // one: treating it as a skip would let a real regression turn into a
    // green run on a later attempt.
    if !erl_available() || !epmd_available() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let fixture = start_trace_node().ok_or_else(|| {
                "trace fixture failed to start (not a toolchain-absence skip)".to_string()
            })?;

            let mut trace_live = try_connect_to_fixture(&fixture)?;
            let recipe = Recipe {
                patterns: vec![Pattern::Mfa {
                    module: Atom::known("lists"),
                    function: Atom::known("seq"),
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

/// Scenario 4: receive-enabled sessions discriminate events with the
/// sender node.
///
/// OTP 27+ dbg installs patterns on its own trace session. The receive
/// discriminator must therefore go through `dbg:tpe/2`, the
/// session-aware route through the dbg server that owns the tracer;
/// the legacy `erlang:trace_pattern/3` stages the event pattern on the
/// unrelated default session, where the tracer never sees it. This
/// pins the observable outcome: receive events carry the match-spec
/// result, and for a local sender it equals the peer node.
#[test]
fn receive_events_carry_the_peer_node_discriminator() {
    use erly_trace::events::TraceEventKind;

    // The toolchain-absence skip happens once, up front. A fixture start
    // that fails inside the retry loop is a failed attempt and must stay
    // one: treating it as a skip would let a real regression turn into a
    // green run on a later attempt.
    if !erl_available() || !epmd_available() {
        return;
    }
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let fixture = start_trace_node().ok_or_else(|| {
                "trace fixture failed to start (not a toolchain-absence skip)".to_string()
            })?;

            let mut trace_live = try_connect_to_fixture(&fixture)?;
            let peer_node = trace_live.peer().name.as_str().to_owned();
            let recipe = Recipe {
                patterns: vec![],
                processes: ProcessSelector::All,
                flags: ProcessFlags {
                    recv: true,
                    ..ProcessFlags::default()
                },
                limits: Limits {
                    max_events: None,
                    max_duration: Some(Duration::from_secs(20)),
                    read_timeout: Some(Duration::from_secs(2)),
                },
            };

            let mut session = trace_live
                .trace(&recipe)
                .map_err(|e| format!("trace start: {e:?}"))?;

            // The all-process recv recipe sees every mailbox arrival on
            // the peer (the fixture loop, rex, net_kernel, ...), so a
            // discriminated receive event arrives quickly. Bound the
            // wait generously: workspace-parallel load slows the peer.
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut discriminated = false;
            while Instant::now() < deadline {
                match session.next_event() {
                    Ok(Some(TraceEvent::Trace(msg))) => {
                        if let TraceEventKind::Receive {
                            pam_result: Some(node),
                            ..
                        } = &msg.event
                        {
                            let expected = Term::Atom(Atom::known(&peer_node));
                            if node == &expected {
                                discriminated = true;
                                break;
                            }
                            return Err(format!(
                                "receive discriminator {node:?} does not match peer {peer_node}"
                            ));
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return Err(
                            "session stopped before a discriminated receive event".to_string()
                        );
                    }
                    Err(e) => return Err(format!("read: {e:?}")),
                }
            }
            let _ = session.stop();
            if !discriminated {
                return Err(
                    "no receive event carried the node discriminator within 15s".to_string()
                );
            }
            drop(trace_live);
            Ok(())
        },
    );

    result.expect("all retry attempts failed");
}
