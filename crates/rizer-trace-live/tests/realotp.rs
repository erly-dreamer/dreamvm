//! Real-OTP integration tests for `rizer-trace-live`.
//!
//! All tests are `#[ignore]` by default. Run with:
//!   cargo test -p rizer-trace-live --test realotp -- --ignored
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the test prints a hint and
//! returns without failing.
//!
//! Per the scope doc Definition of done: two scenarios:
//! 1. *Happy path + iterate-to-completion*: connect, run a recipe
//!    against `lists:seq/2` with `max_events = 10`, assert the
//!    expected events flow and post-condition trace state is clear
//!    after `Drop`.
//! 2. *Explicit stop mid-session*: connect, start a recipe, consume
//!    a few events, call `stop()`, assert the trace state is clear
//!    within one RPC round-trip.
//!
//! Mirrors `crates/rizer-cluster/tests/realotp.rs` in structure.

use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{AddressFamily, ConnectOptions};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::{Atom, NodeName};
use rizer_trace_events::TraceEvent;
use rizer_trace_live::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
    StopReason, TraceLive,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
}

struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        let child = Command::new("epmd")
            .arg("-daemon")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        thread::sleep(Duration::from_millis(200));
        Some(Self { child, port })
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = Command::new("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct OtpNodeGuard {
    child: Child,
}

impl Drop for OtpNodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn epmd_available() -> bool {
    match Command::new("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!("hint: `epmd` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

fn erl_available() -> bool {
    match Command::new("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg("halt().")
        .output()
    {
        Ok(_) => true,
        Err(_) => {
            eprintln!("hint: `erl` not found on PATH; install OTP via `mise install`");
            false
        }
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// Build a connected TraceLive against a fresh OTP node, returning
/// the node guard, the live tracer, and the local-caller / RPC pair
/// for follow-up post-condition probes.
struct OtpFixture {
    _epmd: EpmdGuard,
    _node: OtpNodeGuard,
    epmd_port: u16,
    node_name: String,
    cookie: &'static str,
}

fn start_otp_node() -> Option<OtpFixture> {
    if !epmd_available() || !erl_available() {
        return None;
    }
    let epmd_port = free_port();
    let dist_port = free_port();
    let epmd = EpmdGuard::start(epmd_port)?;
    let node_name = "tracelivetest@127.0.0.1";
    let cookie = "rizer_testcookie";

    // -kernel + dist port pinning + workload script: spawn a small
    // process that calls lists:seq/2 in a loop so the trace pattern
    // has steady traffic.
    let workload = "spawn(fun Loop() -> _ = lists:seq(1, 5), \
                   timer:sleep(20), Loop() end), timer:sleep(infinity)";
    let erl_child = Command::new("erl")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .arg("-name")
        .arg(node_name)
        .arg("-setcookie")
        .arg(cookie)
        .arg("-noshell")
        .arg("-noinput")
        .arg("-kernel")
        .arg("inet_dist_listen_min")
        .arg(dist_port.to_string())
        .arg("-kernel")
        .arg("inet_dist_listen_max")
        .arg(dist_port.to_string())
        .arg("-epmd_port")
        .arg(epmd_port.to_string())
        .arg("-eval")
        .arg(workload)
        .spawn()
        .ok()?;

    thread::sleep(Duration::from_millis(800));

    Some(OtpFixture {
        _epmd: epmd,
        _node: OtpNodeGuard { child: erl_child },
        epmd_port,
        node_name: node_name.to_string(),
        cookie,
    })
}

fn connect_options(epmd_port: u16) -> ConnectOptions {
    ConnectOptions {
        epmd: rizer_epmd_blocking::ConnectOptions {
            port: epmd_port,
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
        },
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        address_family: AddressFamily::V4,
        connect_timeout: Duration::from_secs(10),
        ..Default::default()
    }
}

fn connect_to_fixture(fixture: &OtpFixture) -> TraceLive {
    let local_node = NodeName::parse("tlclient@127.0.0.1").expect("valid local");
    let local = HandshakeIdentity::new(local_node, 1, HandshakeRole::Initiator, DFlags::default());
    let peer = NodeName::parse(&fixture.node_name).expect("valid peer");
    let opts = connect_options(fixture.epmd_port);
    TraceLive::connect(&local, &peer, fixture.cookie, &opts).expect("TraceLive::connect")
}

/// Probe the remote node via a fresh dist connection: returns true
/// iff `erlang:whereis(dbg)` returns the atom `undefined` (indicating
/// the dbg server is gone, i.e. `dbg:stop_clear()` ran).
fn dbg_is_clear(fixture: &OtpFixture) -> bool {
    let local_node = NodeName::parse("tlprobe@127.0.0.1").expect("valid probe");
    let local = HandshakeIdentity::new(
        local_node.clone(),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse(&fixture.node_name).expect("valid peer");
    let opts = connect_options(fixture.epmd_port);
    let mut conn = match rizer_erldist_blocking::connect(&local, &peer, fixture.cookie, &opts) {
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
    let mut rpc = Rpc::new(local_caller).expect("Rpc::new");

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
#[ignore]
fn iterate_to_completion_clears_trace_state() {
    let fixture = match start_otp_node() {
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

/// Scenario 2: explicit stop mid-session. Cleanup happens within
/// one RPC round-trip (graceful path).
#[test]
#[ignore]
fn explicit_stop_clears_trace_state() {
    let fixture = match start_otp_node() {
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
