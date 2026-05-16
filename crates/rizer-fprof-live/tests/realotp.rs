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
//! Per the scope doc DoD: connect, call `trace_start`, sleep 200ms,
//! call `trace_stop`, call `profile_file`, assert `Ok(())` and that
//! the fprof server on the remote has profile data (verified via a
//! second sample cycle without error).

use std::time::Duration;

use rizer_fprof_live::{FprofLive, FprofProcs};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};

fn connect_to_fixture(fixture: &OtpFixture) -> FprofLive {
    let local = fixture.local_identity("fproflive");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    FprofLive::connect(&local, &peer, fixture.cookie(), &opts).expect("FprofLive::connect")
}

/// Sample: trace 50ms to a named file, then profile. Assert ok.
#[test]
#[ignore = "blocked by same Pattern-restriction class as rizer-eprof-live: \
            fprof:profile/1 with default tracing on a real OTP node takes \
            far longer than any reasonable client-side RPC budget. See \
            docs/crates/rizer-eprof-live.md open question 4 -- the same \
            restricted-pattern fix applies here."]
fn sample_returns_ok() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    // Use a unique filename to avoid collisions with other test runs.
    let trace_file = "rizer_fprof_live_test.trace";

    let result = live.sample(trace_file, &FprofProcs::All, Duration::from_millis(50));
    eprintln!("sample result: {result:?}");
    assert!(
        result.is_ok(),
        "expected sample(50ms) to succeed; got {result:?}"
    );

    live.close();
}

/// Fine-grained: trace_start -> trace_stop -> profile_file lifecycle.
#[test]
#[ignore = "blocked by Pattern-restriction; see sample_returns_ok"]
fn trace_start_stop_profile_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest2")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let trace_file = "rizer_fprof_live_test2.trace";

    live.trace_start(trace_file, &FprofProcs::All)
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
#[test]
#[ignore = "blocked by Pattern-restriction; see sample_returns_ok"]
fn two_sample_cycles_both_succeed() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("fproflivetest3")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let result1 = live.sample(
        "rizer_cycle1.trace",
        &FprofProcs::All,
        Duration::from_millis(30),
    );
    eprintln!("cycle 1: {result1:?}");
    assert!(result1.is_ok(), "cycle 1 failed: {result1:?}");

    let result2 = live.sample(
        "rizer_cycle2.trace",
        &FprofProcs::All,
        Duration::from_millis(30),
    );
    eprintln!("cycle 2: {result2:?}");
    assert!(result2.is_ok(), "cycle 2 failed: {result2:?}");

    live.close();
}
