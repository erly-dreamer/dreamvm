//! Real-OTP integration tests for `rizer-instrument-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-instrument-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done: connect, call `allocations`
//! with default options, assert at least one origin is returned (binaries
//! are tagged by default in OTP 28 so the call should succeed); call
//! `carriers` with default options, assert at least one carrier is
//! returned.

use std::time::Duration;

use rizer_instrument_blocking::{
    AllocationsOptions, CarriersOptions, InstrumentClient, InstrumentClientError,
};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> InstrumentClient {
    fixture
        .connect_live_with_retry(
            "ilclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| InstrumentClient::connect(local, peer, cookie, opts).ok(),
            // `carriers` with default options is read-only and safe to use
            // as a sentinel; it doesn't require any special emu flags and
            // will not trigger the histogram-knob badarg path.
            |live| match live.carriers(&CarriersOptions::default()) {
                Ok(_) => SentinelStep::Ready,
                Err(InstrumentClientError::NodeDown { .. })
                | Err(InstrumentClientError::RpcTimeout { .. })
                | Err(InstrumentClientError::UnexpectedReply { .. })
                | Err(InstrumentClientError::BadRpc { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("carriers sentinel: {e:?}")),
            },
        )
        .expect("warmed InstrumentClient within 10s")
}

/// Connect, call `allocations` with default options, assert at least one
/// origin is returned (OTP 28 tags binaries by default so `not_enabled`
/// should not fire). Call `carriers`, assert at least one carrier entry.
///
/// Was previously `#[ignore]`'d on the (incorrect) belief that
/// `instrument:allocations` needs `+Mim true`. That flag was removed
/// in OTP 21 along with the old instrument interface
/// (`erts/doc/notes.md` OTP-14961); the modern interface needs no
/// emu flag for the binary / driver / nif_internal origins this test
/// asserts on. Verified standalone against the mise-pinned OTP 28.3.
#[test]
fn allocations_and_carriers_default_options() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("instrumentlivetest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let allocs = live
        .allocations(&AllocationsOptions::default())
        .expect("allocations call");
    assert!(
        !allocs.origins().is_empty(),
        "expected at least one allocation origin with default OTP 28 config; got none -- \
         check that +Muatags or equivalent block tagging is enabled on the node"
    );
    eprintln!(
        "allocations: {} origins, histogram_start={}",
        allocs.origins().len(),
        allocs.histogram_start()
    );

    let carriers = live
        .carriers(&CarriersOptions::default())
        .expect("carriers call");
    assert!(
        !carriers.carriers().is_empty(),
        "expected at least one carrier with default OTP 28 config"
    );
    eprintln!("carriers: {} entries", carriers.carriers().len());

    live.close();
}

/// Negative path: `histogram_width: Some(0)` violates the `>= 1` guard in
/// the BIF, which triggers `error(badarg)` inside `dispatch_gather`. OTP's
/// `rpc:call/4` wraps the exception as `{badrpc, {'EXIT', badarg}}` via
/// `rpcify_exception/1` (rpc.erl lines 540-563), so the live wrapper
/// surfaces `InstrumentClientError::BadRpc` with the EXIT tuple as the reason.
#[test]
fn allocations_zero_histogram_width_surfaces_badrpc() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("instrumentbadargtest")) {
        Some(f) => f,
        None => return,
    };

    let mut live = connect_to_fixture(&fixture);

    let opts = AllocationsOptions {
        histogram_width: Some(0),
        ..AllocationsOptions::default()
    };
    let result = live.allocations(&opts);
    match result {
        Err(InstrumentClientError::BadRpc { call, reason }) => {
            eprintln!("BadRpc call: {call:?}");
            eprintln!("BadRpc reason: {reason:?}");
        }
        other => {
            panic!("expected Err(InstrumentClientError::BadRpc {{ .. }}), got: {other:?}");
        }
    }

    live.close();
}
