//! Real-OTP integration tests for `rizer-trace-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-trace-live --test realotp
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

use std::thread;
use std::time::Duration;

use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::Atom;
use rizer_trace_events::TraceEvent;
use rizer_trace_live::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
    StopReason, TraceLive,
};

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

fn connect_to_fixture(fixture: &OtpFixture) -> TraceLive {
    let local = fixture.local_identity("tlclient");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    TraceLive::connect(&local, &peer, fixture.cookie(), &opts).expect("TraceLive::connect")
}

/// Probe the remote node via a fresh dist connection: returns true
/// iff `erlang:whereis(dbg)` returns the atom `undefined` (indicating
/// the dbg server is gone, i.e. `dbg:stop_clear()` ran).
fn dbg_is_clear(fixture: &OtpFixture) -> bool {
    let local = fixture.local_identity("tlprobe");
    let local_node = local.node_name.clone();
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    let mut conn = match rizer_erldist_blocking::connect(&local, &peer, fixture.cookie(), &opts) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("probe connect failed: {e:?}");
            return false;
        }
    };
    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let mut rpc = Rpc::new(local_caller, false).expect("Rpc::new");

    // Call `erlang:whereis(dbg)` -- returns `undefined` when the dbg
    // server is gone (i.e. `dbg:stop_clear()` ran), or a pid when it
    // is still alive.
    let args = Term::List {
        elements: vec![Term::Atom(atom("dbg"))],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(atom("erlang"), atom("whereis"), args);
    use rizer_erldist_blocking::DistConnection;
    DistConnection::send(&mut conn, msg).expect("probe send");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let remaining = deadline.saturating_duration_since(now);
        let events =
            match DistConnection::poll(&mut conn, remaining.min(Duration::from_millis(200))) {
                Ok(v) => v,
                Err(_) => return false,
            };
        for ev in &events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => {
                // `erlang:whereis/1` returns either the atom `undefined`
                // when the registered name is gone, or a `Pid` when it
                // is still alive.
                return matches!(reply, Term::Atom(a) if a.as_str() == "undefined");
            }
            Status::Pending => continue,
            Status::Unknown => return false,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Scenario 1: iterate to completion. Recipe matches `lists:seq/2`
/// with `max_events = 10`. Asserts events flow and trace state is
/// clear after `Drop`.
#[test]
#[ignore = "intermittent fresh-connection NodeDown under workspace-parallel load. TraceLive has no read-only sentinel RPC (only trace() which is stateful), so it cannot use the OtpFixture::connect_live_with_retry helper today. Removing the gate needs either a no-op probe method on TraceLive or refactoring connect_to_fixture to retry via a bare DistConnection."]
fn iterate_to_completion_clears_trace_state() {
    let fixture = match start_trace_node() {
        Some(f) => f,
        None => return,
    };

    {
        let mut trace_live = connect_to_fixture(&fixture);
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

        let session = trace_live.trace(&recipe).expect("trace start");
        let events: Vec<_> = session.collect();
        assert!(
            events.iter().all(Result::is_ok),
            "expected only Ok events, got: {events:?}"
        );
        assert!(
            !events.is_empty(),
            "expected at least one event for lists:seq/2; the workload calls it every 20ms"
        );
        // Confirm at least one event is a Call event for lists:seq.
        let saw_seq_call = events.iter().any(|e| match e {
            Ok(TraceEvent::Trace(msg)) => format!("{:?}", msg.event).contains("Call"),
            _ => false,
        });
        assert!(saw_seq_call, "expected a Call event for lists:seq/2");
    }
    // Drop fired naive cleanup. Allow a moment for the bytes to drain
    // and rex to process the call.
    thread::sleep(Duration::from_millis(500));
    assert!(
        dbg_is_clear(&fixture),
        "post-condition: dbg:get_tracer/0 should return `undefined` after Drop"
    );
}

/// Scenario 3: RemoteRefused when another dbg:tracer() owner is already
/// running on the target node.
///
/// Pre-starts `dbg:tracer()` on the fixture node via `-eval` before
/// `TraceLive::trace` attempts to claim the tracer slot. The second
/// `dbg:tracer/2` call on the node should return `{error, already_started}`,
/// which surfaces as `TraceLiveError::RemoteRefused`.
#[test]
#[ignore = "intermittent fresh-connection NodeDown under workspace-parallel load. TraceLive has no read-only sentinel RPC (only trace() which is stateful), so it cannot use the OtpFixture::connect_live_with_retry helper today. Removing the gate needs either a no-op probe method on TraceLive or refactoring connect_to_fixture to retry via a bare DistConnection."]
fn trace_returns_remote_refused_when_tracer_already_running() {
    // Boot a node that immediately starts dbg:tracer() so the tracer
    // slot is claimed before we connect.
    const PRESTART_EVAL: &str = "dbg:tracer(), timer:sleep(infinity)";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("tracerefusetest").eval(PRESTART_EVAL))
    {
        Some(f) => f,
        None => return,
    };

    let mut trace_live = connect_to_fixture(&fixture);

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
        Err(rizer_trace_live::TraceLiveError::RemoteRefused { call, reason }) => {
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
            panic!("expected Err(TraceLiveError::RemoteRefused {{ .. }}), got Ok(_)");
        }
        Err(other) => {
            panic!("expected TraceLiveError::RemoteRefused {{ .. }}, got: {other:?}");
        }
    }
}

/// Scenario 2: explicit stop mid-session. Cleanup happens within
/// one RPC round-trip (graceful path).
#[test]
#[ignore = "intermittent fresh-connection NodeDown under workspace-parallel load. TraceLive has no read-only sentinel RPC (only trace() which is stateful), so it cannot use the OtpFixture::connect_live_with_retry helper today. Removing the gate needs either a no-op probe method on TraceLive or refactoring connect_to_fixture to retry via a bare DistConnection."]
fn explicit_stop_clears_trace_state() {
    let fixture = match start_trace_node() {
        Some(f) => f,
        None => return,
    };

    let mut trace_live = connect_to_fixture(&fixture);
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

    let mut session = trace_live.trace(&recipe).expect("trace start");
    // Pull a couple of events to confirm the stream is live.
    let mut count = 0;
    for _ in 0..3 {
        if session.next_event().expect("read").is_some() {
            count += 1;
        }
    }
    assert!(count >= 1, "expected at least one event before stop");

    let summary = session.stop().expect("explicit stop");
    assert_eq!(summary.stop_reason, StopReason::UserStop);
    assert!(summary.events_seen >= 1);

    thread::sleep(Duration::from_millis(200));
    assert!(
        dbg_is_clear(&fixture),
        "post-condition: dbg:get_tracer/0 should return `undefined` after stop()"
    );
    drop(trace_live);
}
