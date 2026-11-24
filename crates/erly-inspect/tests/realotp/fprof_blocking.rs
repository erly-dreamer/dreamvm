use std::time::Duration;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_inspect::fprof::blocking::{FprofClient, FprofClientError, FprofProcs};

fn connect_to_fixture(fixture: &OtpFixture) -> FprofClient {
    fixture
        .connect_live_with_retry(
            "fproflive",
            Duration::from_secs(10),
            |local, peer, cookie, opts| FprofClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.probe() {
                Ok(_) => SentinelStep::Ready,
                Err(FprofClientError::NodeDown { .. })
                | Err(FprofClientError::RpcTimeout { .. })
                | Err(FprofClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("probe sentinel: {e:?}")),
            },
        )
        .expect("warmed FprofClient within 10s")
}

/// Sample: trace 50ms to a named file, then profile. Assert ok.
///
/// Uses `FprofProcs::New` to limit trace volume to near-zero (no new
/// processes are spawned during the sleep window), so `profile_file`
/// completes quickly. See module-level doc for the rationale.
#[test]
fn sample_returns_ok() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    // Write to the Cargo-managed integration-test scratch dir so traces
    // don't pollute the crate directory or get committed by accident.
    let trace_file = concat!(
        env!("CARGO_TARGET_TMPDIR"),
        "/erly_fprof_blocking_test.trace"
    );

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
fn trace_start_stop_profile_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest2")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let trace_file = concat!(
        env!("CARGO_TARGET_TMPDIR"),
        "/erly_fprof_blocking_test2.trace"
    );

    live.trace_start(trace_file, &FprofProcs::New, false)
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
fn two_sample_cycles_both_succeed() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let result1 = live.sample(
        concat!(env!("CARGO_TARGET_TMPDIR"), "/erly_cycle1.trace"),
        &FprofProcs::New,
        Duration::from_millis(30),
    );
    eprintln!("cycle 1: {result1:?}");
    assert!(result1.is_ok(), "cycle 1 failed: {result1:?}");

    let result2 = live.sample(
        concat!(env!("CARGO_TARGET_TMPDIR"), "/erly_cycle2.trace"),
        &FprofProcs::New,
        Duration::from_millis(30),
    );
    eprintln!("cycle 2: {result2:?}");
    assert!(result2.is_ok(), "cycle 2 failed: {result2:?}");

    live.close();
}
