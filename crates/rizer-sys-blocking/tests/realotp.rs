//! Real-OTP integration tests for `rizer-sys-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-sys-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `get_status(code_server)` returns a `SysStatus` with `module = code_server`
//!   and `sys_state = Running`. `pdict` / `debug` / `misc` are preserved as
//!   opaque `Term` and shape-checked only structurally -- their contents are
//!   not pinned because code_server's pdict may legitimately be empty.
//! - `get_state(code_server)` returns `BadRpc`: code_server is a hand-rolled
//!   sys process that does not implement `system_get_state`; OTP wraps the
//!   exception as `{badrpc, {'EXIT', {unknown_system_msg, get_state}}}`, which
//!   rizer correctly surfaces as `SysClientError::BadRpc` (propagated from
//!   `SysError::BadRpc`). This is a correctness fix: the pre-sweep decoder
//!   silently passed the badrpc envelope through as `Ok(state)`, fabricating a
//!   state from an error reply.
//! - `log(code_server, Get)` returns `Events(_)` or `Ok`. For a well-behaved
//!   gen_server `debug_cmd({log, get}, Debug)` returns `{ok, [Events]}` per
//!   sys.erl line 1042. However, `code_server` is a hand-rolled sys-protocol
//!   process (not a gen_server): its `do_sys_cmd` catch-all handles all
//!   `{debug, _What}` messages with a blanket `{SysState, ok, Misc}` reply
//!   (code_server.erl line 238). Consequently `log(code_server, Get)` returns
//!   bare `ok` on OTP 28, not `{ok, []}`. Both variants are acceptable: the
//!   test confirms the decode path completed without error.
//! - `statistics(code_server, Get)` returns either `NoStatistics` or `Stats(_)`
//!   depending on whether stats are on.
//! - `suspend(name_local(atom))` returns `Ok(())` against a real gen_server;
//!   a subsequent `get_status` reports `SysState::Suspended`; `resume` returns
//!   `Ok(())` and status flips back to `SysState::Running`.
//!
//! `code_server` is always present on every OTP node (started by the kernel
//! application) and implements the sys protocol directly (it is not a
//! gen_server). It is the ideal no-setup target for integration tests.
//! Per ADR 0016, no separate oracle file.

use std::time::{Duration, Instant};

use rizer_erldist_blocking::DistConnection;
use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, PollStep, SentinelStep, poll_until};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::Atom;
use rizer_sys::{LogFlag, LogReply, StatisticsFlag, StatisticsReply, SysState, name_local};
use rizer_sys_blocking::{SysClient, SysClientError};

fn code_server_name() -> rizer_etf::Term {
    name_local(Atom::from_utf8(b"code_server").unwrap())
}

fn connect_to_fixture(fixture: &OtpFixture) -> SysClient {
    fixture
        .connect_live_with_retry(
            "sysclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| SysClient::connect(local, peer, cookie, opts).ok(),
            |live| {
                // Use a short probe timeout so each sentinel iteration does not
                // burn multiple seconds from the budget. The default 5s rpc_timeout
                // is appropriate for production use but too long for a boot-race
                // probe where most iterations succeed quickly once the node is up.
                //
                // Use get_status rather than get_state: code_server is a
                // hand-rolled sys-protocol process that does not implement
                // system_get_state, so get_state reliably returns
                // {badrpc, {'EXIT', {unknown_system_msg, get_state}}}. That is
                // a real error (BadRpc), not a transient boot condition --
                // probing with it would spin for the full budget.
                // get_status IS supported by code_server (it is part of the
                // core sys protocol) and returns a recognisable SysStatus
                // once the node is ready.
                live.set_rpc_timeout(Duration::from_millis(500));
                match live.get_status(code_server_name()) {
                    Ok(_) => SentinelStep::Ready,
                    Err(SysClientError::NodeDown { .. })
                    | Err(SysClientError::RpcTimeout { .. })
                    | Err(SysClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                    Err(e) => SentinelStep::Fatal(format!("get_status sentinel: {e:?}")),
                }
            },
        )
        .expect("warmed SysClient within 10s")
}

/// End-to-end test: all four BIFs against a real OTP node's `code_server`.
///
/// `code_server` is started by the kernel application on every OTP node and
/// implements the sys protocol directly (not a gen_server). No custom callback
/// module or boot-eval is required.
#[test]
fn sys_live_against_real_otp() {
    let spec = OtpNodeSpec::new("systest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);
    let name = code_server_name();

    // -- get_status(code_server) --
    // Poll to handle the transient boot race where dist is up but code_server
    // hasn't finished initialising yet.
    let status = poll_until(
        || match live.get_status(name.clone()) {
            Ok(s) if matches!(s.sys_state, SysState::Running) => PollStep::Found(s),
            Ok(_) => PollStep::NotYet,
            Err(SysClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("get_status error: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("get_status(code_server): {msg}"));

    eprintln!(
        "get_status(code_server): module={} sys_state={:?}",
        status.module.as_str(),
        status.sys_state
    );
    assert_eq!(
        status.module.as_str(),
        "code_server",
        "module should be code_server; got {}",
        status.module.as_str()
    );
    assert!(
        matches!(status.sys_state, SysState::Running),
        "code_server should be running; got {:?}",
        status.sys_state
    );

    // -- get_state(code_server) --
    // code_server is a hand-rolled sys-protocol process that does NOT implement
    // system_get_state (added in OTP for gen_server/gen_statem). Calling
    // sys:get_state(code_server) elicits {badrpc, {'EXIT', {unknown_system_msg,
    // get_state}}} from the remote node. The codec's is_badrpc check fires and
    // surfaces this as SysClientError::BadRpc (propagated from SysError::BadRpc).
    // This is the right error: the remote process rejected the call with a
    // documented OTP badrpc envelope; it is not a protocol violation.
    //
    // Before the BadRpc detection sweep, parse_get_state_reply silently returned
    // Ok({badrpc, {'EXIT', ...}}) for this reply, fabricating a "state" from an
    // error envelope. That was a correctness bug: the test now verifies the
    // decoder correctly rejects the badrpc reply rather than passing it through.
    let get_state_result = live.get_state(name.clone());
    eprintln!("get_state(code_server): {get_state_result:?}");
    assert!(
        matches!(
            get_state_result,
            Err(SysClientError::BadRpc {
                call: "sys:get_state",
                ..
            })
        ),
        "code_server does not implement system_get_state; expected BadRpc, \
         got {get_state_result:?}"
    );

    // -- log(code_server, Get) --
    // For a well-behaved gen_server `debug_cmd({log, get}, Debug)` returns
    // `{ok, [Events]}` (sys.erl line 1042), so the decoder produces
    // `LogReply::Events(_)`. But `code_server` is a hand-rolled sys-protocol
    // process: its `do_sys_cmd` blanket-matches `{debug, _What}` and returns
    // bare `ok` regardless of the flag (code_server.erl line 238). Both
    // `LogReply::Ok` and `LogReply::Events(_)` are therefore acceptable here;
    // the test confirms the decode path completed without error.
    let log_result = live.log(name.clone(), LogFlag::Get).expect("log");
    eprintln!("log(code_server, Get): {log_result:?}");
    match &log_result {
        LogReply::Ok => {
            eprintln!("  code_server returned bare ok for debug/get (blanket do_sys_cmd handler)");
        }
        LogReply::Events(evs) => {
            eprintln!("  {} log event(s)", evs.len());
        }
    }

    // -- statistics(code_server, Get) --
    let stats_result = live
        .statistics(name.clone(), StatisticsFlag::Get)
        .expect("statistics");
    eprintln!("statistics(code_server, Get): {stats_result:?}");
    match &stats_result {
        StatisticsReply::Ok => {
            // Should not happen for 'get' flag; OTP returns {ok, _}.
            // But leave a breadcrumb rather than panicking.
            eprintln!("  [note] statistics returned bare ok for get flag -- unexpected");
        }
        StatisticsReply::NoStatistics => {
            eprintln!("  statistics not enabled on code_server (expected if not started)");
        }
        StatisticsReply::Stats(s) => {
            eprintln!(
                "  reductions={} messages_in={} messages_out={}",
                s.reductions, s.messages_in, s.messages_out
            );
            // Field-level invariants against real OTP. Catches
            // positional-field misdecoding (the SysStatus.module
            // bug shape -- field-index off-by-one in a positional
            // proplist parse). reductions must be non-zero on any
            // process that has actually run code (the gen_server
            // serving statistics has at least answered our call).
            // Message counts cannot exceed reductions (each message
            // costs at least one reduction to handle).
            assert!(
                s.reductions > 0,
                "reductions should be > 0 for a process that handled our call"
            );
            assert!(
                s.messages_in <= s.reductions,
                "messages_in ({}) must not exceed reductions ({})",
                s.messages_in,
                s.reductions
            );
            assert!(
                s.messages_out <= s.reductions,
                "messages_out ({}) must not exceed reductions ({})",
                s.messages_out,
                s.reductions
            );
        }
    }
    // All three variants are structurally acceptable; the test confirms the
    // decoder worked end-to-end and field positions match the OTP spec.

    live.close();
}

// ---------------------------------------------------------------------------
// Trivial gen_server used in the suspend / resume test.
//
// Named `rizer_sys_realotp_subject` so it cannot collide with any OTP
// system module. The `start_link` call is issued via a one-shot RPC
// connection (same pattern `OtpFixture::compile_and_load` uses internally);
// the process registers itself under its module name and stays alive until
// the fixture node exits.
// ---------------------------------------------------------------------------

const GEN_SERVER_SOURCE: &str = "\
-module(rizer_sys_realotp_subject).
-behaviour(gen_server).
-export([start_link/0, init/1, handle_call/3, handle_cast/2]).

start_link() -> gen_server:start_link({local, ?MODULE}, ?MODULE, [], []).
init([]) -> {ok, initial_state}.
handle_call(get, _From, S) -> {reply, S, S};
handle_call({set, V}, _From, _S) -> {reply, ok, V}.
handle_cast(_, S) -> {noreply, S}.
";

/// Make a one-shot RPC call to `Module:Function(Args)` on the fixture peer.
/// Returns the raw reply `Term` on success, panics on any transport or
/// timeout failure.
fn one_shot_rpc(fixture: &OtpFixture, module: &str, function: &str, args: Term) -> Term {
    let peer = fixture.peer_node_name();
    let mut opts = fixture.connect_options();
    opts.connect_timeout = Duration::from_secs(5);
    let overall_deadline = Instant::now() + Duration::from_secs(20);
    let module_atom = Atom::from_utf8(module.as_bytes()).expect("module atom");
    let function_atom = Atom::from_utf8(function.as_bytes()).expect("function atom");
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        assert!(
            Instant::now() < overall_deadline,
            "one_shot_rpc: deadline exceeded after {attempt} attempts"
        );
        let local_id = fixture.local_identity(&format!("sysrpc_{attempt}"));
        let mut conn =
            match rizer_erldist_blocking::connect(&local_id, &peer, fixture.cookie(), &opts) {
                Ok(c) => c,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
        let lc = match LocalCaller::try_from(&local_id) {
            Ok(lc) => lc,
            Err(_) => panic!("one_shot_rpc: could not build LocalCaller"),
        };
        let mut rpc = Rpc::new(lc, false);
        let (pending_id, msg) = rpc.call(module_atom.clone(), function_atom.clone(), args.clone());
        if DistConnection::send(&mut conn, msg).is_err() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let attempt_deadline = (Instant::now() + Duration::from_secs(5)).min(overall_deadline);
        let result = loop {
            let now = Instant::now();
            if now >= attempt_deadline {
                break None;
            }
            let remaining = attempt_deadline.saturating_duration_since(now);
            let events =
                match DistConnection::poll(&mut conn, remaining.min(Duration::from_millis(200))) {
                    Ok(v) => v,
                    Err(_) => break None,
                };
            for ev in &events {
                rpc.on_event(ev);
            }
            match rpc.poll(pending_id) {
                Status::Ready(reply) => break Some(reply),
                Status::Pending => continue,
                Status::Unknown => break None,
            }
        };
        if let Some(reply) = result {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `suspend` and `resume` round-trip against a real gen_server loaded via
/// `OtpFixture::compile_and_load`.
///
/// Sequence:
/// 1. Compile and load a trivial gen_server (`rizer_sys_realotp_subject`).
/// 2. Start it via a one-shot RPC (`Module:start_link()`); the process
///    registers itself locally under its module name.
/// 3. Assert `get_status` reports `SysState::Running`.
/// 4. Call `suspend` -- assert `Ok(())`.
/// 5. Assert `get_status` now reports `SysState::Suspended`.
/// 6. Call `resume` -- assert `Ok(())`.
/// 7. Assert `get_status` is back to `SysState::Running`.
///
/// The fixture uses a distinct EPMD short name (`systestdestr`) from the
/// existing `systest` fixture so both can run in parallel without
/// EPMD-colliding.
#[test]
fn sys_live_suspend_resume_against_real_otp() {
    let spec = OtpNodeSpec::new("systestdestr");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    // Load the trivial gen_server module onto the peer.
    let module_atom = fixture
        .compile_and_load(GEN_SERVER_SOURCE)
        .expect("compile_and_load rizer_sys_realotp_subject");
    eprintln!("loaded module: {}", module_atom.as_str());

    // Start the gen_server via `erlang:spawn/3` (not direct `start_link` RPC).
    //
    // `gen_server:start_link/3` links the started process to the calling
    // process. When called directly from an RPC connection, the calling
    // process is the transient rpc group leader; if the dist connection drops
    // (triggering a retry in one_shot_rpc), the rpc process exits and kills
    // the gen_server. Using `erlang:spawn/3` instead means the spawned
    // process becomes the gen_server's parent and stays alive (blocking
    // inside `start_link`) for the lifetime of the gen_server. We
    // synchronize via the connect_live_with_retry sentinel which confirms
    // `get_status` returns Running before proceeding.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(module_atom.clone()),
            Term::Atom(Atom::from_utf8(b"start_link").unwrap()),
            Term::Nil, // empty arg list for start_link/0
        ],
        tail: Box::new(Term::Nil),
    };
    let spawn_reply = one_shot_rpc(&fixture, "erlang", "spawn", spawn_args);
    eprintln!("erlang:spawn reply: {spawn_reply:?}");
    assert!(
        matches!(spawn_reply, Term::Pid(_)),
        "erlang:spawn should return a Pid, got {spawn_reply:?}"
    );

    // Connect SysClient and wait for the sentinel (the process is registered
    // under its module name).
    let subject_name = name_local(module_atom.clone());
    let mut live = fixture
        .connect_live_with_retry(
            "sysclientdestr",
            Duration::from_secs(10),
            |local, peer, cookie, opts| SysClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.get_status(subject_name.clone()) {
                Ok(s) if matches!(s.sys_state, SysState::Running) => SentinelStep::Ready,
                Ok(_) => SentinelStep::Transient,
                Err(SysClientError::NodeDown { .. })
                | Err(SysClientError::RpcTimeout { .. })
                | Err(SysClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("get_status sentinel: {e:?}")),
            },
        )
        .expect("warmed SysClient within 10s");

    // -- Assert Running before suspend --
    let status_before = poll_until(
        || match live.get_status(subject_name.clone()) {
            Ok(s) if matches!(s.sys_state, SysState::Running) => PollStep::Found(s),
            Ok(_) => PollStep::NotYet,
            Err(SysClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("get_status error: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("get_status before suspend: {msg}"));
    eprintln!(
        "get_status before suspend: module={} sys_state={:?}",
        status_before.module.as_str(),
        status_before.sys_state
    );
    // `SysStatus.module` is the behaviour module (gen_server), not the
    // callback module -- OTP's wire shape is {status, Pid, {module, gen_server}, ...}.
    assert_eq!(
        status_before.module.as_str(),
        "gen_server",
        "module field in SysStatus should be gen_server (the behaviour), got {}",
        status_before.module.as_str()
    );
    assert!(
        matches!(status_before.sys_state, SysState::Running),
        "expected Running before suspend, got {:?}",
        status_before.sys_state
    );

    // -- suspend --
    live.suspend(subject_name.clone()).expect("suspend");
    eprintln!("suspend: ok");

    // -- Assert Suspended --
    // Poll briefly: OTP processes suspend asynchronously (the suspend message
    // is queued; the process handles it on the next sys dispatch). In practice
    // the round-trip RPC confirms the process has handled the suspend before
    // returning ok, so this first poll should succeed immediately.
    let status_suspended = poll_until(
        || match live.get_status(subject_name.clone()) {
            Ok(s) if matches!(s.sys_state, SysState::Suspended) => PollStep::Found(s),
            Ok(s) => {
                eprintln!("  still {:?}, retrying", s.sys_state);
                PollStep::NotYet
            }
            Err(SysClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("get_status error after suspend: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("get_status after suspend: {msg}"));
    eprintln!(
        "get_status after suspend: sys_state={:?}",
        status_suspended.sys_state
    );
    assert!(
        matches!(status_suspended.sys_state, SysState::Suspended),
        "expected Suspended after suspend, got {:?}",
        status_suspended.sys_state
    );

    // -- resume --
    live.resume(subject_name.clone()).expect("resume");
    eprintln!("resume: ok");

    // -- Assert Running again --
    let status_after = poll_until(
        || match live.get_status(subject_name.clone()) {
            Ok(s) if matches!(s.sys_state, SysState::Running) => PollStep::Found(s),
            Ok(s) => {
                eprintln!("  still {:?} after resume, retrying", s.sys_state);
                PollStep::NotYet
            }
            Err(SysClientError::UnexpectedReply { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("get_status error after resume: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("get_status after resume: {msg}"));
    eprintln!(
        "get_status after resume: sys_state={:?}",
        status_after.sys_state
    );
    assert!(
        matches!(status_after.sys_state, SysState::Running),
        "expected Running after resume, got {:?}",
        status_after.sys_state
    );

    live.close();
}
