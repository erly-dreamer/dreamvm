//! Real-OTP integration test for `OtpNodeSpec::with_coverage_support`.
//!
//! Skips only when `epmd` / `erl` are absent. With both present, a fixture
//! that fails to start (including the `code:coverage_support/0` probe
//! rejecting the build) fails the test.
//! Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test with_coverage_support
//!
//! The load-bearing assertion: on the mise-pinned OTP (OTP 29,
//! BEAMASM enabled by default), the fixture starts and is `Some`.
//! If this test fails on a standard dev build, the coverage probe is
//! incorrectly rejecting a viable OTP build.

#![cfg(feature = "otp-harness")]

mod support;

use dreamvm_test_support::otp_harness::{OtpFixture, OtpNodeSpec};

#[test]
fn fixture_starts_when_coverage_support_is_present() {
    let Some(fixture) = support::started_or_skip(
        OtpFixture::start(&OtpNodeSpec::new("covtest_probe").with_coverage_support()),
        "with_coverage_support",
    ) else {
        return;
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
