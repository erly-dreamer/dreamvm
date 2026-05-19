//! Real-OTP integration tests for `rizer-fprof-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-fprof-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc DoD: connect, call `trace_start`, sleep 50ms,
//! call `trace_stop`, call `profile_file`, assert `Ok(())`.
//!
//! **Why `FprofProcs::New` instead of `FprofProcs::All`:**
//! fprof traces via `erlang:trace_pattern({'_','_','_'}, MatchSpec, [local])`
//! which enables call tracing on every function in every loaded module
//! globally (unlike eprof, which accepts a per-call pattern restriction).
//! With `FprofProcs::All` on a real OTP node, even a 50ms window captures
//! call events from every running process (scheduler, kernel, supervision
//! trees, etc.), producing a multi-MB trace file that `fprof:profile/1`
//! reads and processes for many seconds -- well beyond the 30s
//! `DEFAULT_RPC_TIMEOUT`. This is a fundamental fprof design constraint,
//! not a missing pattern-restriction API.
//!
//! `FprofProcs::New` traces only processes spawned after tracing starts.
//! During our 50ms sleep window essentially no new user processes are
//! spawned, so the trace file is near-empty and `profile/1` completes in
//! milliseconds. The tests verify the API sequence round-trips cleanly
//! against real OTP without protocol errors.
//!
//! For production use of fprof with full process coverage, tool builders
//! should retrieve the trace file from the remote filesystem (fprof's
//! design is file-oriented) and analyse it locally, rather than waiting
//! for `profile/1` to run on the remote node over a dist connection.

use std::time::Duration;

use rizer_fprof_live::{FprofLive, FprofLiveError, FprofProcs};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> FprofLive {
    fixture
        .connect_live_with_retry(
            "fproflive",
            Duration::from_secs(10),
            |local, peer, cookie, opts| FprofLive::connect(local, peer, cookie, opts).ok(),
            |live| match live.probe() {
                Ok(_) => SentinelStep::Ready,
                Err(FprofLiveError::NodeDown { .. })
                | Err(FprofLiveError::RpcTimeout { .. })
                | Err(FprofLiveError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
            },
        )
        .expect("warmed FprofLive within 10s")
}

/// Sample: trace 50ms to a named file, then profile. Assert ok.
///
/// Uses `FprofProcs::New` to limit trace volume to near-zero (no new
/// processes are spawned during the sleep window), so `profile_file`
/// completes quickly. See module-level doc for the rationale.
#[test]
#[ignore = "fprof:profile/1 hangs (~30s+ -> RpcTimeout). Same root cause \
            as eprof:analyze/2: the second io:format/2 in fprof's \
            trace-handler print path routes through OTP-side \
            group_leader() = user_drv on the -noshell peer node and \
            blocks waiting for its (absent) shell. The MONITOR_P \
            auto-reply now lives in rizer-rpc (rizer-rpc::Rpc::on_event \
            queues MONITOR_P_EXIT/noproc for any peer monitor targeting \
            self_pid, draining via take_outbound), but OTP synthesises \
            the monitor's DOWN locally for our stale-creation external \
            pid and never sends MONITOR_P on the wire -- so this test \
            is gated on the user_drv path, not the MONITOR_P path. See \
            docs/upstream-footguns.md 'eprof:analyze/2 and \
            fprof:profile/1 hang on -noshell peer nodes'."]
fn sample_returns_ok() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    // Use a unique filename to avoid collisions with other test runs.
    let trace_file = "rizer_fprof_live_test.trace";

    let result = live.sample(trace_file, &FprofProcs::New, Duration::from_millis(50));
    eprintln!("sample result: {result:?}");
    assert!(
        result.is_ok(),
        "expected sample(50ms, New) to succeed; got {result:?}"
    );

    live.close();
}

/// Fine-grained: trace_start -> trace_stop -> profile_file lifecycle.
///
/// Uses `FprofProcs::New` for the same reason as `sample_returns_ok`.
#[test]
#[ignore = "fprof:profile/1 -noshell user_drv io:format/2 hang; \
            see sample_returns_ok"]
fn trace_start_stop_profile_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest2")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let trace_file = "rizer_fprof_live_test2.trace";

    live.trace_start(trace_file, &FprofProcs::New)
        .expect("trace_start");
    eprintln!("trace_start ok");

    // Give the BEAM a moment to accumulate some trace events.
    std::thread::sleep(Duration::from_millis(50));

    live.trace_stop().expect("trace_stop");
    eprintln!("trace_stop ok");

    live.profile_file(trace_file).expect("profile_file");
    eprintln!("profile_file ok");

    live.close();
}

/// Two successive sample cycles succeed (server is reused between calls).
///
/// Uses `FprofProcs::New` for the same reason as `sample_returns_ok`.
#[test]
#[ignore = "fprof:profile/1 -noshell user_drv io:format/2 hang; \
            see sample_returns_ok"]
fn two_sample_cycles_both_succeed() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let result1 = live.sample(
        "rizer_cycle1.trace",
        &FprofProcs::New,
        Duration::from_millis(30),
    );
    eprintln!("cycle 1: {result1:?}");
    assert!(result1.is_ok(), "cycle 1 failed: {result1:?}");

    let result2 = live.sample(
        "rizer_cycle2.trace",
        &FprofProcs::New,
        Duration::from_millis(30),
    );
    eprintln!("cycle 2: {result2:?}");
    assert!(result2.is_ok(), "cycle 2 failed: {result2:?}");

    live.close();
}
