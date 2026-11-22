//! Bounded child processes: a test's child and every process it starts run in
//! one process group, which is killed when the child exits or at its wall-clock
//! bound, so no VM a leg started outlives the leg.
//!
//! A process that leaves the group (`setsid`, a daemon's double fork) is not
//! killed with it and can keep the child's output pipes open. The drains get
//! [`DRAIN_GRACE`] after the group is killed; a pipe still open then is left to
//! its drain thread, and the run keeps what it had read and says so on stderr.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STDOUT_DONE_BIT: u8 = 1 << 0;
const STDERR_DONE_BIT: u8 = 1 << 1;

#[derive(Default)]
struct DrainState {
    done_count: u8,
    done_mask: u8,
}

#[derive(Default)]
struct DrainNotifier {
    state: Mutex<DrainState>,
    cv: Condvar,
}

impl DrainNotifier {
    fn mark_done(&self, bit: u8) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if (guard.done_mask & bit) == 0 {
            guard.done_mask |= bit;
            guard.done_count = guard.done_count.saturating_add(1);
        }
        self.cv.notify_all();
    }
}

/// How long the output drains may run on after the child ends or is killed.
/// Its group is dead by then, so only a process that left the group still
/// holds a pipe once this passes.
pub const DRAIN_GRACE: Duration = Duration::from_secs(2);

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

/// One output pipe, read by its own thread into a buffer the waiter can take
/// whether or not the thread has finished.
struct Drain {
    bytes: Arc<Mutex<Vec<u8>>>,
    thread: JoinHandle<std::io::Result<()>>,
    notifier: Arc<DrainNotifier>,
    bit: u8,
}

impl Drain {
    fn start(mut pipe: impl Read + Send + 'static, notifier: Arc<DrainNotifier>, bit: u8) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&bytes);
        let thread_notifier = Arc::clone(&notifier);
        let thread = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            let result = loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(n) => sink
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => break Err(e),
                }
            };
            thread_notifier.mark_done(bit);
            result
        });
        Self {
            bytes,
            thread,
            notifier,
            bit,
        }
    }

    /// What the pipe carried, once its writers close or at `deadline`. `false`
    /// for the flag when the pipe closed; `true` when it was still open and the
    /// drain thread was left to finish on its own.
    ///
    /// # Panics
    ///
    /// Panics when the pipe cannot be read.
    fn finish(self, deadline: Instant) -> (String, bool) {
        let finished = {
            let mut guard = self
                .notifier
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            while (guard.done_mask & self.bit) == 0 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                let (next_guard, _) = self
                    .notifier
                    .cv
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
            }
            (guard.done_mask & self.bit) != 0
        };
        let held_open = !finished;
        if !held_open {
            self.thread
                .join()
                .expect("join drain thread")
                .expect("drain bounded output");
        }
        let bytes = std::mem::take(&mut *self.bytes.lock().unwrap_or_else(PoisonError::into_inner));
        (String::from_utf8_lossy(&bytes).into_owned(), held_open)
    }
}

/// A spawned child in its own process group whose pipes are drained from the
/// moment it starts. Dropping it kills the whole group and reaps the child.
pub struct BoundedChild {
    child: Child,
    start: Instant,
    stdout: Option<Drain>,
    stderr: Option<Drain>,
    notifier: Arc<DrainNotifier>,
    group: rustix::process::Pid,
    armed: bool,
}

impl BoundedChild {
    /// The child's pid, which is also its process group.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Non-blocking check for whether the child process has already exited.
    pub(crate) fn try_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    fn kill_group(&self) {
        let _ = rustix::process::kill_process_group(self.group, rustix::process::Signal::KILL);
    }

    /// Wait until the child exits or `wall` passes, waking via a condvar as
    /// soon as the child's output pipes close on exit (with bounded fallback
    /// polling when a descendant keeps a pipe open). On exit the rest of its
    /// process group is killed; on the deadline the whole group is killed and
    /// the child reaped. The drains are then given two seconds
    /// (`DRAIN_GRACE`); a pipe a process outside the group still holds is left
    /// open, and `stderr` ends with a line naming it.
    ///
    /// # Panics
    ///
    /// Panics when the child cannot be polled or reaped, or its output cannot
    /// be read.
    pub fn wait(mut self, wall: Duration) -> Run {
        let mut seen_done: u8 = 0;
        let mut post_eof_polls: u32 = 0;
        let (status, timed_out) = loop {
            if let Some(status) = self.child.try_wait().expect("poll bounded command") {
                self.kill_group();
                break (status, false);
            }
            let elapsed = self.start.elapsed();
            if elapsed >= wall {
                self.kill_group();
                let _ = self.child.kill();
                break (self.child.wait().expect("reap timed-out command"), true);
            }
            let guard = self
                .notifier
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.done_count != seen_done {
                seen_done = guard.done_count;
                drop(guard);
                continue;
            }
            let remaining = wall.saturating_sub(elapsed);
            let slice = if seen_done >= 2 {
                let backoff = match post_eof_polls {
                    0..=4 => Duration::from_micros(100),
                    5..=14 => Duration::from_micros(500),
                    _ => Duration::from_millis(10),
                };
                post_eof_polls = post_eof_polls.saturating_add(1);
                backoff
            } else {
                Duration::from_millis(10)
            };
            let _ = self.notifier.cv.wait_timeout(guard, slice.min(remaining));
        };
        self.armed = false;
        let deadline = Instant::now() + DRAIN_GRACE;
        let (stdout, stdout_open) = self
            .stdout
            .take()
            .expect("drain started at spawn")
            .finish(deadline);
        let (mut stderr, stderr_open) = self
            .stderr
            .take()
            .expect("drain started at spawn")
            .finish(deadline);
        for (name, open) in [("stdout", stdout_open), ("stderr", stderr_open)] {
            if open {
                stderr.push_str(&format!(
                    "\n[bounded: {name} was still open {DRAIN_GRACE:?} after the child ended; \
                     a process outside its group holds it, and what it writes later is not \
                     captured]\n"
                ));
            }
        }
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
            let _ = self.child.kill();
            let _ = self.child.wait();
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
    let notifier = Arc::new(DrainNotifier::default());
    let stdout = Drain::start(
        child.stdout.take().expect("piped stdout"),
        Arc::clone(&notifier),
        STDOUT_DONE_BIT,
    );
    let stderr = Drain::start(
        child.stderr.take().expect("piped stderr"),
        Arc::clone(&notifier),
        STDERR_DONE_BIT,
    );
    BoundedChild {
        child,
        start,
        stdout: Some(stdout),
        stderr: Some(stderr),
        notifier,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A child whose daemonized descendant leaves the group holding stdout ends
    /// its run soon after it exits, with the output it wrote and a note.
    #[test]
    fn a_descendant_outside_the_group_cannot_hold_the_run_open() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "setsid sleep 60 & echo $!; echo started"]);
        let run = run_bounded(cmd, Duration::from_secs(20));
        let mut lines = run.stdout.lines();
        let escaped: i32 = lines
            .next()
            .and_then(|pid| pid.parse().ok())
            .unwrap_or_else(|| panic!("the escaped pid on stdout: {}", run.combined()));
        let escaped = rustix::process::Pid::from_raw(escaped).expect("a positive pid");
        let _ = rustix::process::kill_process(escaped, rustix::process::Signal::KILL);
        assert_eq!(lines.next(), Some("started"), "{}", run.combined());
        assert!(!run.timed_out);
        assert!(
            run.elapsed < Duration::from_secs(10),
            "the run waited {:?} on a pipe it does not own",
            run.elapsed
        );
        assert!(
            run.stderr.contains("[bounded: stdout was still open"),
            "{}",
            run.combined()
        );
    }

    /// Dropping a child that was never waited on kills and reaps it.
    #[test]
    fn dropping_an_unwaited_child_reaps_it() {
        let child = spawn_bounded(Command::new("sleep").arg("60"));
        let pid = rustix::process::Pid::from_raw(child.id() as i32).expect("a positive pid");
        drop(child);
        // A reaped child is no longer this process's to wait for.
        assert_eq!(
            rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG).err(),
            Some(rustix::io::Errno::CHILD)
        );
    }

    #[test]
    fn a_run_keeps_both_streams() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo out; echo err >&2"]);
        let run = run_bounded(cmd, Duration::from_secs(20));
        assert_eq!(
            (run.stdout.as_str(), run.stderr.as_str()),
            ("out\n", "err\n")
        );
        assert_eq!(run.code(), 0);
    }

    #[test]
    fn fast_children_wake_without_polling_floor() {
        // Warm up binary lookup once before timing the batch.
        let warm = run_bounded(Command::new("true"), Duration::from_secs(5));
        assert_eq!(warm.code(), 0);

        let started = Instant::now();
        for _ in 0..10 {
            let run = run_bounded(Command::new("true"), Duration::from_secs(5));
            assert!(!run.timed_out);
            assert_eq!(run.code(), 0);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(50),
            "10 sequential `true` runs took {elapsed:?}, expected < 50 ms without 10 ms polling floor"
        );
    }
}
