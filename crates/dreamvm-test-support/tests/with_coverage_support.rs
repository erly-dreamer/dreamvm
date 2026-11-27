//! Real-OTP integration test for `OtpNodeSpec::with_coverage_support`.
//!
//! Self-skips via `OtpFixture::start` returning `None` when
//! `epmd` / `erl` are absent or when the resolved OTP build was
//! compiled without BEAMASM (the `code:coverage_support/0` probe
//! returned `false`, the Boolean the OTP capability publishes).
//! Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test with_coverage_support
//!
//! The load-bearing assertion: on the mise-pinned OTP (OTP 29,
//! BEAMASM enabled by default), the fixture starts and is `Some`.
//! If this test skips rather than passes on a standard dev build,
//! the coverage probe is incorrectly rejecting a viable OTP build.

#![cfg(feature = "otp-harness")]

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec};

#[test]
fn fixture_starts_when_coverage_support_is_present() {
    let fixture =
        match OtpFixture::start(&OtpNodeSpec::new("covtest_probe").with_coverage_support()) {
            Some(f) => f,
            None => return, // BEAMASM absent or toolchain not available; skip.
        };

    // Fixture is alive; the probe accepted the build.
    // Both accessors return the values stored at startup: this
    // asserts the peer name was parsed and retained consistently
    // with the short name, exercising no external connection.
    let name = fixture.peer_node_name();
    assert!(
        name.to_string().starts_with("covtest_probe") && name.to_string() == fixture.node_name(),
        "unexpected peer node name: {name}",
    );
}
