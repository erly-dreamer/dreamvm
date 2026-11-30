//! Shared by the real-OTP integration tests.

use dreamvm_test_support::otp_harness::{epmd_available, erl_available};

/// Turn a fixture start result into a test decision.
///
/// `None` is a skip only when `erl` or `epmd` is missing from the host. When
/// both are present the fixture failed to start, which is a test failure; the
/// harness has already printed the startup diagnostic to stderr.
pub fn started_or_skip<T>(started: Option<T>, what: &str) -> Option<T> {
    if started.is_none() && erl_available() && epmd_available() {
        panic!(
            "{what} failed to start although erl and epmd are available; see the harness diagnostic on stderr"
        );
    }
    started
}
