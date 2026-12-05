//! Bounded child processes and the deadline scale they run under. The bounded
//! runs themselves live in `dreamvm_test::toolchain`, shared by every crate's
//! tests.

#[allow(unused_imports)] // each test binary uses a different subset
pub use dreamvm_test::toolchain::{
    BoundedChild, Run, output_bounded, run_bounded, spawn_bounded, spawn_bounded_with_input,
    try_spawn_bounded,
};
use std::path::Path;
use std::time::{Duration, Instant};

/// Poll `path` every 25 ms for a positive port number until `timeout`. On
/// timeout, print the last observation so an absent file is distinguishable
/// from an unreadable or not-yet-usable one in the test's own failure output.
pub fn wait_for_port_file(path: &Path, timeout: Duration) -> Option<u16> {
    let deadline = Instant::now() + timeout;
    let mut last_observation;
    loop {
        last_observation = match std::fs::read_to_string(path) {
            Ok(text) => {
                if let Ok(port) = text.trim().parse::<u16>()
                    && port > 0
                {
                    return Some(port);
                }
                format!("{text:?}")
            }
            Err(error) => format!("{error}"),
        };
        if Instant::now() >= deadline {
            eprintln!(
                "wait_for_port_file({}): no usable port within {timeout:?}; last observation: {last_observation}",
                path.display()
            );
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
/// `DREAMVM_TIMEOUT_SCALE` (a positive multiplier) covers the host. Raise it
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
    std::env::var("DREAMVM_TIMEOUT_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(if cfg!(debug_assertions) { 10.0 } else { 1.0 })
}

/// A child the test owns outright: it runs in its own process group, and
/// dropping it on any path, a panic included, kills the group and reaps the
/// child. For children whose stdout the test reads line by line, which
/// [`BoundedChild`] drains instead.
pub struct OwnedChild {
    child: std::process::Child,
}

impl OwnedChild {
    /// Spawn `cmd` in its own process group with stdin closed.
    ///
    /// # Panics
    ///
    /// Panics when `cmd` cannot be spawned.
    pub fn spawn(cmd: &mut std::process::Command) -> Self {
        use std::os::unix::process::CommandExt;
        let child = cmd
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap_or_else(|error| panic!("spawn {cmd:?}: {error}"));
        Self { child }
    }

    /// Like [`spawn`](Self::spawn), returning the spawn error.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when `cmd` cannot be spawned.
    pub fn try_spawn(cmd: &mut std::process::Command) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0)
            .stdin(std::process::Stdio::null())
            .spawn()
            .map(|child| Self { child })
    }

    /// The child's pid, which is also its process group.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// The child's stdout pipe, once.
    pub fn take_stdout(&mut self) -> std::process::ChildStdout {
        self.child.stdout.take().expect("piped stdout")
    }

    /// The exit status if the child has already ended.
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    /// Wait up to `wall` for the child to end; panics, killing the group, past it.
    pub fn wait_within(&mut self, wall: Duration, what: &str) -> std::process::ExitStatus {
        let deadline = Instant::now() + wall;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll child") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "{what} still running after {wall:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(group) = i32::try_from(self.child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
