//! Bounded child processes and the deadline scale they run under.

use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// What a bounded child produced. `stdout` and `stderr` are lossy UTF-8.
pub struct Run {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub elapsed: Duration,
}

impl Run {
    /// The exit code, or -1 when a signal ended the child.
    pub fn code(&self) -> i32 {
        self.status.code().unwrap_or(-1)
    }

    /// stdout followed by stderr, the order every per-file copy used.
    pub fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// A spawned child in its own process group whose pipes are drained from the
/// moment it starts. Dropping it kills the whole group.
pub struct BoundedChild {
    child: Child,
    start: Instant,
    stdout: Option<std::thread::JoinHandle<std::io::Result<Vec<u8>>>>,
    stderr: Option<std::thread::JoinHandle<std::io::Result<Vec<u8>>>>,
    group: rustix::process::Pid,
    armed: bool,
}

impl BoundedChild {
    /// The child's pid, which is also its process group.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    fn kill_group(&self) {
        let _ = rustix::process::kill_process_group(self.group, rustix::process::Signal::KILL);
    }

    /// Poll every 10 ms until the child exits or `wall` passes. On exit the
    /// rest of its process group is killed; on the deadline the whole group is
    /// killed and the child reaped. The drains are joined either way.
    pub fn wait(mut self, wall: Duration) -> Run {
        let (status, timed_out) = loop {
            match self.child.try_wait().expect("poll bounded command") {
                Some(status) => {
                    self.kill_group();
                    break (status, false);
                }
                None if self.start.elapsed() >= wall => {
                    self.kill_group();
                    let _ = self.child.kill();
                    break (self.child.wait().expect("reap timed-out command"), true);
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let drained = |handle: Option<std::thread::JoinHandle<std::io::Result<Vec<u8>>>>| {
            let bytes = handle
                .expect("drain started at spawn")
                .join()
                .expect("join drain thread")
                .expect("drain bounded output");
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let stdout = drained(self.stdout.take());
        let stderr = drained(self.stderr.take());
        self.armed = false;
        Run {
            status,
            stdout,
            stderr,
            timed_out,
            elapsed: self.start.elapsed(),
        }
    }
}

impl Drop for BoundedChild {
    fn drop(&mut self) {
        if self.armed {
            self.kill_group();
        }
    }
}

/// Spawn `cmd` with stdin null, stdout and stderr piped and drained, in its
/// own process group.
pub fn spawn_bounded(cmd: &mut Command) -> BoundedChild {
    use std::io::Read;
    use std::os::unix::process::CommandExt;

    cmd.process_group(0);
    let start = Instant::now();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");
    let group = rustix::process::Pid::from_raw(child.id() as i32)
        .expect("a spawned command has a positive pid");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stdout = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes)?;
        Ok(bytes)
    });
    let stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes)?;
        Ok(bytes)
    });
    BoundedChild {
        child,
        start,
        stdout: Some(stdout),
        stderr: Some(stderr),
        group,
        armed: true,
    }
}

/// Run `cmd` to completion or until `wall`, whichever comes first.
pub fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    spawn_bounded(&mut cmd).wait(wall)
}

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

/// Runs `cmd` in its own process group, as [`run_bounded`] does, and returns
/// its output once it exits; panics if it outlives `wall`, after killing the
/// whole group, so no VM it started is left running.
pub fn output_bounded(cmd: &mut Command, wall: Duration) -> std::process::Output {
    let run = spawn_bounded(cmd).wait(wall);
    assert!(
        !run.timed_out,
        "command outlived {wall:?} and was killed:\n{}",
        run.combined()
    );
    std::process::Output {
        status: run.status,
        stdout: run.stdout.into_bytes(),
        stderr: run.stderr.into_bytes(),
    }
}
