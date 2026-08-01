//! Real-OTP integration tests for `erly-cprof-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-cprof-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc DoD: connect, call `start(All)`, run a small
//! workload via RPC (`lists:seq(1, 100)`), call `analyse()`, call
//! `stop()`, assert non-empty `CprofAnalysis`.

use std::time::Duration;

use erly_cprof_blocking::{CprofClient, CprofClientError, CprofScope};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> CprofClient {
    fixture
        .connect_live_with_retry(
            "cproflive",
            Duration::from_secs(10),
            |local, peer, cookie, opts| CprofClient::connect(local, peer, cookie, opts).ok(),
            // analyse() is read-only and works whether or not profiling
            // has been started -- safe sentinel that doesn't mutate
            // peer-side state.
            |live| match live.analyse() {
                Ok(_) => SentinelStep::Ready,
                Err(CprofClientError::NodeDown { .. })
                | Err(CprofClientError::RpcTimeout { .. })
                | Err(CprofClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("analyse sentinel: {e:?}")),
            },
        )
        .expect("warmed CprofClient within 10s")
}

/// Sample: start(All), sleep 50ms, analyse, stop. Assert non-empty analysis.
#[test]
fn sample_all_returns_nonempty_analysis() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("cproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let analysis = live
        .sample(&CprofScope::All, Duration::from_millis(50))
        .expect("sample(All, 50ms)");

    assert!(
        analysis.total_call_count() > 0,
        "expected non-zero total_call_count; the BEAM always calls something during a 50ms window"
    );
    assert!(
        !analysis.modules().is_empty(),
        "expected at least one module in the analysis"
    );

    eprintln!(
        "sample: total_call_count={}, modules={}",
        analysis.total_call_count(),
        analysis.modules().len()
    );
    for m in analysis.modules().iter().take(5) {
        eprintln!("  {}: {} calls", m.module.as_str(), m.mod_call_count);
    }

    live.close();
}

/// Fine-grained: start(All) -> analyse() -> stop().
#[test]
fn start_analyse_stop_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("cproflivetest2")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let start_count = live.start(&CprofScope::All).expect("start(All)");
    eprintln!("start: {start_count} functions instrumented");
    assert!(
        start_count > 0,
        "expected at least one instrumented function on a loaded OTP node"
    );

    // Give the BEAM a moment to accumulate some calls (this RPC itself
    // is a call that cprof will count).
    let analysis = live.analyse().expect("analyse()");
    eprintln!(
        "analyse: total={}, modules={}",
        analysis.total_call_count(),
        analysis.modules().len()
    );

    let stop_count = live.stop().expect("stop()");
    eprintln!("stop: {stop_count} breakpoints removed");
    assert!(stop_count > 0);

    live.close();
}

/// restart() does not error; counters are zeroed on the remote (analyse
/// counts from the restart RPC itself may still be non-zero).
#[test]
fn restart_does_not_error() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("cproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    live.start(&CprofScope::All).expect("start");

    // First analyse: should have some counts from the start call itself.
    let before = live.analyse().expect("analyse before restart");
    eprintln!("before restart: total={}", before.total_call_count());

    // Restart zeros all counters.
    live.restart().expect("restart");

    // Second analyse immediately after restart: counters should be near zero.
    // (The analyse call itself may add a tiny count, but before was measured
    // without the restart overhead, so before.total >= after.total is likely.
    // We assert restart doesn't error rather than asserting exact zero.)
    let after = live.analyse().expect("analyse after restart");
    eprintln!("after restart: total={}", after.total_call_count());

    live.stop().expect("stop");

    live.close();
}

/// pause() does not error and matches the same scope start() did.
/// Pausing freezes counters in place (unlike restart, which zeroes them,
/// and stop, which removes breakpoints), so a subsequent analyse still
/// returns the accumulated counts.
///
/// The matched-function count is asserted as `pause >= start`, not
/// `pause == start`. Both calls resolve the same pattern -- OTP
/// `cprof.erl:72-73` has `start() -> tr({'_','_','_'}, true) +
/// tr(on_load, true)` and `cprof.erl:249-250` has `pause() ->
/// tr({'_','_','_'}, pause) + tr(on_load, false)`, with `tr/2`
/// (`cprof.erl:399-400`) delegating to `erlang:trace_pattern/3`. But
/// `trace_pattern` reports what `{'_','_','_'}` matched *at the moment of
/// the call*, and `start()`'s `on_load` arm arranges for modules loaded
/// afterwards to be instrumented too. So any lazy code load between the
/// two RPCs -- an `-mode interactive` node loads on first call, and the
/// pause round trip itself can trigger one -- legitimately grows the
/// count. Equality is not something OTP promises; it held only while
/// nothing happened to load in the window, and a full-binary run
/// observed `pause` 33 ahead of `start`.
///
/// The inequality still catches what this test is for: `pause` returning
/// zero, erroring, or resolving some narrower pattern than `start` did.
/// Nothing here purges or unloads code, so the loaded set only grows.
#[test]
fn pause_does_not_error() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("cproflivetest4")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let start_count = live.start(&CprofScope::All).expect("start");
    assert!(
        start_count > 0,
        "expected at least one instrumented function on a loaded OTP node"
    );

    // pause resolves the same pattern start did, so it matches at least as
    // many functions -- more if anything loaded in between. See the doc
    // comment for why this is not an equality.
    let pause_count = live.pause(&CprofScope::All).expect("pause");
    eprintln!("pause: {pause_count} functions matched (start: {start_count})");
    assert!(
        pause_count >= start_count,
        "pause(All) matched {pause_count} functions but start(All) matched \
         {start_count}; pause resolves the same pattern over a loaded set \
         that only grows, so it can never match fewer"
    );

    // Counters survive a pause, so analyse still returns data.
    let after = live.analyse().expect("analyse after pause");
    eprintln!("after pause: total={}", after.total_call_count());

    live.stop().expect("stop");

    live.close();
}
