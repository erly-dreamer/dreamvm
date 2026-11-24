//! Bounded child processes and the deadline scale they run under. The bounded
//! runs themselves live in `dreamvm-test-toolchain`, shared by every crate's
//! tests.

#[allow(unused_imports)] // each test binary uses a different subset
pub use dreamvm_test::toolchain::{BoundedChild, Run, output_bounded, run_bounded, spawn_bounded};
use std::path::Path;
use std::time::{Duration, Instant};

/// Poll `path` every 25 ms for a positive port number until `timeout`.
pub fn wait_for_port_file(path: &Path, timeout: Duration) -> Option<u16> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(port) = text.trim().parse::<u16>()
            && port > 0
        {
            return Some(port);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Multiply a deadline written for a release build on an idle host by
/// [`timeout_scale`].
pub fn scaled(base: std::time::Duration) -> std::time::Duration {
    base.mul_f64(timeout_scale())
}

/// How much slower this build and this machine are than the release build on an
/// idle host that a scaled deadline is written for.
///
/// A test that drives the `dreamvm` binary runs whatever profile the test
/// binary itself was built with, and for anything that executes BEAM code the
/// gap between the profiles is not subtle. Measured on
/// `dream_mix_test_exunit_suite_matches_otp`'s cold `mix test`: 3.1s release
/// against 32-35s debug, so roughly ten to one. A deadline written as one
/// constant therefore describes only one of the two builds, and the debug build
/// is the one that actually runs in every ordinary sweep.
///
/// Ten is the low end of that spread rather than its middle. A leg that is
/// nothing but BEAM execution pays more: the same 58-line `compile:forms/2`
/// measured 509ms in a release build and 7.48s in a debug one, roughly fifteen
/// to one. So a leg whose cost is dominated by compiling or interpreting, rather
/// than by process startup and I/O, wants its base sized from a debug
/// measurement rather than from a release one divided by ten.
///
/// Load is the second multiplier and the one this cannot know: the same cold
/// `mix test` measured 33s alone and 85s inside a saturated whole-workspace
/// run. So the build is handled here, where it is knowable, and
/// `DREAM_TEST_TIMEOUT_SCALE` (a positive multiplier) covers the host. Raise it
/// on a loaded CI runner rather than editing the constants, so the numbers keep
/// describing the work instead of the worst environment anyone has run them in.
///
/// This deliberately does NOT scale every bounded subprocess call. A test that
/// makes several of them has to fit all of them inside nextest's whole-test cap,
/// so how much of that budget one call may take is a per-test judgment; only the
/// legs that run BEAM code on DREAM's interpreter call [`scaled`], and the legs
/// that shell out to the pinned OTP toolchain take flat constants because
/// DREAM's build profile does not touch them.
pub fn timeout_scale() -> f64 {
    std::env::var("DREAM_TEST_TIMEOUT_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(if cfg!(debug_assertions) { 10.0 } else { 1.0 })
}
