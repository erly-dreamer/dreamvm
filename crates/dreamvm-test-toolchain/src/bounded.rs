//! Bounded child processes: a test's child and every process it starts run in
//! one process group, which is killed when the child exits or at its wall-clock
//! bound, so no VM a leg started outlives the leg.

use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// What a bounded child produced. `stdout` and `stderr` are lossy UTF-8.
pub struct Run {
    /// How the child ended: `SIGKILL` when the bound ended it.
    pub status: ExitStatus,
    /// Everything the child wrote to stdout.
    pub stdout: String,
    /// Everything the child wrote to stderr.
    pub stderr: String,
    /// Whether the wall-clock bound killed the child.
    pub timed_out: bool,
    /// How long the child ran.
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
    ///
    /// # Panics
    ///
    /// Panics when the child cannot be polled or reaped, or its output cannot
    /// be read.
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
///
/// # Panics
///
/// Panics when `cmd` cannot be spawned.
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

/// Runs `cmd` in its own process group, as [`run_bounded`] does, and returns
/// its output once it exits; panics if it outlives `wall`, after killing the
/// whole group, so no VM it started is left running.
///
/// # Panics
///
/// Panics when the child outlives `wall`, with everything it wrote, or when it
/// cannot be spawned or reaped.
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
