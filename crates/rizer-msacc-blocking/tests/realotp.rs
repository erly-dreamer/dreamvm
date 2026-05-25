//! Real-OTP integration tests for `rizer-msacc-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-msacc-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done: connect, call `available()` and
//! assert true; call `sample(Duration::from_millis(100))` and assert the
//! returned `MsaccData::threads()` is non-empty; call `stats()` and
//! assert the same. OTP 28 enables microstate accounting by default.

use std::time::Duration;

use rizer_msacc_blocking::{MsaccClient, MsaccClientError, MsaccKind};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> MsaccClient {
    fixture
        .connect_live_with_retry(
            "msaccclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| MsaccClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.available() {
                Ok(_) => SentinelStep::Ready,
                Err(MsaccClientError::NodeDown { .. })
                | Err(MsaccClientError::RpcTimeout { .. })
                | Err(MsaccClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("available sentinel: {e:?}")),
            },
        )
        .expect("warmed MsaccClient within 10s")
}

/// Connect, call `available()` (assert true), `sample(100ms)` (assert
/// non-empty threads), `stats()` (assert non-empty threads).
///
/// OTP 28 enables microstate accounting by default, so all three calls
/// should succeed and return scheduler-thread data.
#[test]
fn available_sample_stats_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("msacclivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    // available()
    let is_available = live.available().expect("available() call");
    assert!(
        is_available,
        "OTP 28 microstate accounting should be available by default"
    );
    eprintln!("available: {is_available}");

    // sample(100ms)
    let sample_data = live
        .sample(Duration::from_millis(100))
        .expect("sample(100ms) call");
    assert!(
        !sample_data.threads().is_empty(),
        "sample() must return at least one thread (every BEAM has schedulers)"
    );
    assert_eq!(
        sample_data.kind(),
        MsaccKind::Data,
        "msacc:stats/0 returns msacc_data kind"
    );
    eprintln!(
        "sample: {} threads, kind={:?}",
        sample_data.threads().len(),
        sample_data.kind()
    );
    for t in sample_data.threads() {
        eprintln!(
            "  {:?}#{:?}: {} states",
            t.thread_type,
            t.id,
            t.counters.len()
        );
    }

    // stats()
    let snap = live.stats().expect("stats() call");
    assert!(
        !snap.threads().is_empty(),
        "stats() must return at least one thread"
    );
    eprintln!(
        "stats: {} threads, kind={:?}",
        snap.threads().len(),
        snap.kind()
    );

    live.close();
}
