//! Bounded child processes: a test's child and every process it starts run in
//! one process group, which is killed when the child exits or at its wall-clock
//! bound, so no VM a leg started outlives the leg.
//!
//! A process that leaves the group (`setsid`, a daemon's double fork) is not
//! killed with it and can keep the child's output pipes open. The drains get
//! `DRAIN_GRACE` after the group is killed; a pipe still open then is left to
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

/// Maximum bytes retained per output stream (`stdout` or `stderr`). Bytes past
/// this budget are still drained from the pipe so the child never blocks, but
/// are discarded rather than buffered without bound.
const MAX_DRAIN_BYTES: usize = 16 * 1024 * 1024;

/// What a bounded child produced. `stdout` and `stderr` are lossy UTF-8, each
/// bounded to the first 16 MiB (`MAX_DRAIN_BYTES`) written to its stream.
pub struct Run {
    /// How the child ended: `SIGKILL` when the bound ended it.
    pub status: ExitStatus,
    /// Stdout converted with `String::from_utf8_lossy`; the 16 MiB
    /// (`MAX_DRAIN_BYTES`) cap bounds the captured raw byte stream before
    /// that conversion.
    pub stdout: String,
    /// Stderr converted with `String::from_utf8_lossy`; the 16 MiB
    /// (`MAX_DRAIN_BYTES`) cap bounds the captured raw byte stream before
    /// that conversion. On [`BoundedChild::wait`] and [`run_bounded`], a
    /// trailing diagnostic line is appended if either stream exceeded the
    /// 16 MiB cap or remained open past `DRAIN_GRACE` (whereas
    /// [`output_bounded`] panics).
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

struct RawRun {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_open: bool,
    stderr_open: bool,
    stdout_truncated: usize,
    stderr_truncated: usize,
    timed_out: bool,
    elapsed: Duration,
}

#[derive(Default)]
struct DrainBuffer {
    bytes: Vec<u8>,
    truncated_bytes: usize,
    closed: bool,
}

/// One output pipe, read by its own thread into a bounded buffer the waiter
/// can snapshot whether or not the thread has finished.
struct Drain {
    buffer: Arc<Mutex<DrainBuffer>>,
    thread: JoinHandle<std::io::Result<()>>,
    notifier: Arc<DrainNotifier>,
    bit: u8,
}

impl Drain {
    fn start(pipe: impl Read + Send + 'static, notifier: Arc<DrainNotifier>, bit: u8) -> Self {
        Self::start_with_limit(pipe, notifier, bit, MAX_DRAIN_BYTES)
    }

    fn start_with_limit(
        mut pipe: impl Read + Send + 'static,
        notifier: Arc<DrainNotifier>,
        bit: u8,
        max_bytes: usize,
    ) -> Self {
        let buffer = Arc::new(Mutex::new(DrainBuffer::default()));
        let sink = Arc::clone(&buffer);
        let thread_notifier = Arc::clone(&notifier);
        let thread = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            let result = loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        let mut guard = sink.lock().unwrap_or_else(PoisonError::into_inner);
                        if !guard.closed {
                            let remaining = max_bytes.saturating_sub(guard.bytes.len());
                            let take = n.min(remaining);
                            if take > 0 {
                                guard.bytes.extend_from_slice(&chunk[..take]);
                            }
                            guard.truncated_bytes = guard.truncated_bytes.saturating_add(n - take);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => break Err(e),
                }
            };
            thread_notifier.mark_done(bit);
            result
        });
        Self {
            buffer,
            thread,
            notifier,
            bit,
        }
    }

    fn close_capture(&self) {
        let dropped = {
            let mut guard = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
            guard.closed = true;
            std::mem::take(&mut guard.bytes)
        };
        drop(dropped);
    }

    /// Raw bytes the pipe carried, once its writers close or at `deadline`.
    /// Returns `(bytes, held_open, truncated_bytes)`. Capture is closed
    /// atomically with taking the snapshot so a detached reader discards any
    /// later bytes instead of buffering them.
    ///
    /// # Panics
    ///
    /// Panics when the pipe cannot be read.
    fn finish(self, deadline: Instant) -> (Vec<u8>, bool, usize) {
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
        let mut guard = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
        guard.closed = true;
        let bytes = std::mem::take(&mut guard.bytes);
        let truncated = guard.truncated_bytes;
        (bytes, held_open, truncated)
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
    /// Dropping this releases the writer thread that holds the child's stdin
    /// open, which closes it.
    stdin_open: Option<std::sync::mpsc::Sender<()>>,
}

impl BoundedChild {
    /// Close the child's stdin so it reads end of input. A no-op for a child
    /// spawned with null stdin or whose stdin is already closed.
    pub fn close_stdin(&mut self) {
        self.stdin_open = None;
    }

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

    fn wait_raw(mut self, wall: Duration) -> RawRun {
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
        let (stdout, stdout_open, stdout_truncated) = self
            .stdout
            .take()
            .expect("drain started at spawn")
            .finish(deadline);
        let (stderr, stderr_open, stderr_truncated) = self
            .stderr
            .take()
            .expect("drain started at spawn")
            .finish(deadline);
        RawRun {
            status,
            stdout,
            stderr,
            stdout_open,
            stderr_open,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            elapsed: self.start.elapsed(),
        }
    }

    /// Wait until the child exits or `wall` passes, waking via a condvar as
    /// soon as the child's output pipes close on exit (with bounded fallback
    /// polling when a descendant keeps a pipe open). On exit the rest of its
    /// process group is killed; on the deadline the whole group is killed and
    /// the child reaped. Each stream retains at most 16 MiB (`MAX_DRAIN_BYTES`),
    /// draining and discarding any excess bytes with a note appended to `stderr`.
    /// The drains are then given two seconds (`DRAIN_GRACE`); a pipe a process
    /// outside the group still holds is left open, and `stderr` ends with a line
    /// naming it.
    ///
    /// # Panics
    ///
    /// Panics when the child cannot be polled or reaped, or its output cannot
    /// be read.
    pub fn wait(self, wall: Duration) -> Run {
        let raw = self.wait_raw(wall);
        let stdout = String::from_utf8_lossy(&raw.stdout).into_owned();
        let mut stderr = String::from_utf8_lossy(&raw.stderr).into_owned();
        for (name, open) in [("stdout", raw.stdout_open), ("stderr", raw.stderr_open)] {
            if open {
                stderr.push_str(&format!(
                    "\n[bounded: {name} was still open {DRAIN_GRACE:?} after the child ended; \
                     a process outside its group holds it, and what it writes later is not \
                     captured]\n"
                ));
            }
        }
        for (name, truncated) in [
            ("stdout", raw.stdout_truncated),
            ("stderr", raw.stderr_truncated),
        ] {
            if truncated > 0 {
                stderr.push_str(&format!(
                    "\n[bounded: {name} exceeded {MAX_DRAIN_BYTES} bytes; {truncated} trailing \
                     bytes were drained and discarded]\n"
                ));
            }
        }
        Run {
            status: raw.status,
            stdout,
            stderr,
            timed_out: raw.timed_out,
            elapsed: raw.elapsed,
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
        if let Some(drain) = &self.stdout {
            drain.close_capture();
        }
        if let Some(drain) = &self.stderr {
            drain.close_capture();
        }
    }
}

fn spawn_bounded_with<FStdout, FStderr>(
    cmd: &mut Command,
    stdin: Stdio,
    start_stdout: FStdout,
    start_stderr: FStderr,
) -> std::io::Result<BoundedChild>
where
    FStdout: FnOnce(std::process::ChildStdout, Arc<DrainNotifier>, u8) -> Drain,
    FStderr: FnOnce(std::process::ChildStderr, Arc<DrainNotifier>, u8) -> Drain,
{
    use std::os::unix::process::CommandExt;

    cmd.process_group(0);
    let start = Instant::now();
    let child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let group = rustix::process::Pid::from_raw(child.id() as i32)
        .expect("a spawned command has a positive pid");
    let notifier = Arc::new(DrainNotifier::default());
    // Arm cleanup immediately after launch so any panic while starting either
    // drain thread still kills the process group and reaps the child on unwind.
    let mut bounded = BoundedChild {
        child,
        start,
        stdout: None,
        stderr: None,
        notifier: Arc::clone(&notifier),
        group,
        armed: true,
        stdin_open: None,
    };
    let stdout_pipe = bounded.child.stdout.take().expect("piped stdout");
    bounded.stdout = Some(start_stdout(
        stdout_pipe,
        Arc::clone(&notifier),
        STDOUT_DONE_BIT,
    ));
    let stderr_pipe = bounded.child.stderr.take().expect("piped stderr");
    bounded.stderr = Some(start_stderr(stderr_pipe, notifier, STDERR_DONE_BIT));
    Ok(bounded)
}

/// Spawn `cmd` with stdin null, stdout and stderr piped and drained, in its
/// own process group.
///
/// # Panics
///
/// Panics when `cmd` cannot be spawned.
pub fn spawn_bounded(cmd: &mut Command) -> BoundedChild {
    try_spawn_bounded(cmd).expect("spawn bounded command")
}

/// [`spawn_bounded`] that returns the spawn error, for callers that treat a
/// missing program as an answer rather than a failure.
///
/// # Errors
///
/// Returns the I/O error when `cmd` cannot be spawned.
pub fn try_spawn_bounded(cmd: &mut Command) -> std::io::Result<BoundedChild> {
    spawn_bounded_with(cmd, Stdio::null(), Drain::start, Drain::start)
}

/// [`spawn_bounded`] with `input` written to the child's stdin, which then
/// stays open, as a terminal's does, until [`BoundedChild::close_stdin`] or
/// the child is reaped or dropped. Pass `b""` for an open but silent stdin.
///
/// A background thread writes `input`, so a child that reads slowly, or not at
/// all, cannot delay the caller or its deadline.
///
/// # Panics
///
/// Panics when `cmd` cannot be spawned.
pub fn spawn_bounded_with_input(cmd: &mut Command, input: &[u8]) -> BoundedChild {
    use std::io::Write;

    let mut child = spawn_bounded_with(cmd, Stdio::piped(), Drain::start, Drain::start)
        .expect("spawn bounded command");
    let mut stdin = child.child.stdin.take().expect("piped stdin");
    let input = input.to_vec();
    let (open, released) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        // A write error means the child is gone; there is nothing left to feed.
        if stdin.write_all(&input).is_ok() {
            // Returns once the sender is dropped, then `stdin` drops and the
            // child reads end of input.
            let _ = released.recv();
        }
    });
    child.stdin_open = Some(open);
    child
}

/// Run `cmd` to completion or until `wall`, whichever comes first. Each stream
/// retains at most 16 MiB; excess bytes are drained and reported on `stderr`.
pub fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    spawn_bounded(&mut cmd).wait(wall)
}

fn output_from_raw(raw: RawRun, wall: Duration, max_bytes: usize) -> std::process::Output {
    assert!(
        !raw.timed_out,
        "command outlived {wall:?} and was killed:\n{}{}",
        String::from_utf8_lossy(&raw.stdout),
        String::from_utf8_lossy(&raw.stderr),
    );
    assert!(
        raw.stdout_truncated == 0 && raw.stderr_truncated == 0,
        "command output exceeded {max_bytes}-byte stream cap \
         (stdout truncated {} bytes, stderr truncated {} bytes)",
        raw.stdout_truncated,
        raw.stderr_truncated,
    );
    assert!(
        !raw.stdout_open && !raw.stderr_open,
        "command output capture was incomplete after {DRAIN_GRACE:?} \
         (stdout still open: {}, stderr still open: {})",
        raw.stdout_open,
        raw.stderr_open,
    );
    std::process::Output {
        status: raw.status,
        stdout: raw.stdout,
        stderr: raw.stderr,
    }
}

/// Runs `cmd` in its own process group, as [`run_bounded`] does, and returns
/// its exact raw `stdout` and `stderr` bytes once it exits. Each stream is
/// capped at 16 MiB; below that cap, captured bytes are returned verbatim with
/// no UTF-8 transcoding or synthetic diagnostics.
///
/// # Panics
///
/// Panics when the child outlives `wall` (after killing the whole group), when
/// either stream exceeds the 16 MiB capture cap, when a pipe remains held open
/// past `DRAIN_GRACE` by a process outside the group, or when the child
/// cannot be spawned or reaped.
pub fn output_bounded(cmd: &mut Command, wall: Duration) -> std::process::Output {
    let raw = spawn_bounded(cmd).wait_raw(wall);
    output_from_raw(raw, wall, MAX_DRAIN_BYTES)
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

    #[test]
    fn drain_caps_retained_bytes_while_continuing_to_drain_pipe() {
        use std::io::Write;

        let (reader, mut writer) = std::io::pipe().expect("create pipe");
        let notifier = Arc::new(DrainNotifier::default());
        let drain = Drain::start_with_limit(reader, notifier, STDOUT_DONE_BIT, 64);

        let payload = vec![b'x'; 4096];
        writer.write_all(&payload).expect("write payload");
        drop(writer);

        let (captured, held_open, truncated) =
            drain.finish(Instant::now() + Duration::from_secs(5));
        assert!(!held_open);
        assert_eq!(captured.len(), 64);
        assert!(captured.iter().all(|&b| b == b'x'));
        assert_eq!(truncated, 4096 - 64);
    }

    #[test]
    fn detached_drain_discards_bytes_after_finish_snapshot() {
        use std::io::Write;

        let (reader, mut writer) = std::io::pipe().expect("create pipe");
        let notifier = Arc::new(DrainNotifier::default());
        let drain = Drain::start_with_limit(reader, Arc::clone(&notifier), STDOUT_DONE_BIT, 1024);
        let shared_buf = Arc::clone(&drain.buffer);

        writer.write_all(b"before").expect("write before");
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
            .len()
            < 6
        {
            assert!(
                Instant::now() < deadline,
                "reader did not capture initial bytes"
            );
            std::thread::sleep(Duration::from_millis(2));
        }

        // Snapshot while writer is still open, using an expired deadline.
        let (captured, held_open, truncated) = drain.finish(Instant::now());
        assert!(held_open);
        assert_eq!(captured, b"before");
        assert_eq!(truncated, 0);

        // Subsequent writes must be drained without being buffered.
        writer.write_all(b"after-close-bytes").expect("write after");
        drop(writer);

        let mut guard = notifier
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while (guard.done_mask & STDOUT_DONE_BIT) == 0 {
            let rem = wait_deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "detached reader did not observe EOF");
            let (next, _) = notifier
                .cv
                .wait_timeout(guard, rem)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next;
        }
        drop(guard);

        let buf = shared_buf.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(buf.closed);
        assert!(
            buf.bytes.is_empty(),
            "detached drain must not buffer bytes after finish, found {:?}",
            buf.bytes
        );
        assert_eq!(buf.bytes.capacity(), 0);
    }

    #[test]
    fn close_capture_releases_buffered_capacity() {
        use std::io::Write;

        let (reader, mut writer) = std::io::pipe().expect("create pipe");
        let notifier = Arc::new(DrainNotifier::default());
        let drain = Drain::start_with_limit(reader, notifier, STDOUT_DONE_BIT, 4096);
        let shared_buf = Arc::clone(&drain.buffer);

        writer.write_all(&vec![b'a'; 1024]).expect("write bytes");
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
            .len()
            < 1024
        {
            assert!(Instant::now() < deadline, "reader did not buffer bytes");
            std::thread::sleep(Duration::from_millis(2));
        }

        drain.close_capture();
        {
            let buf = shared_buf.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(buf.closed);
            assert!(buf.bytes.is_empty());
            assert_eq!(buf.bytes.capacity(), 0);
        }
        drop(writer);
    }

    #[test]
    fn output_bounded_panics_on_truncated_or_incomplete_capture() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf '%200s' ''"]);
        let raw = spawn_bounded_with(
            &mut cmd,
            Stdio::null(),
            |pipe, notifier, bit| Drain::start_with_limit(pipe, notifier, bit, 64),
            |pipe, notifier, bit| Drain::start_with_limit(pipe, notifier, bit, 64),
        )
        .expect("spawn")
        .wait_raw(Duration::from_secs(10));
        let status = raw.status;
        let truncated_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            output_from_raw(raw, Duration::from_secs(10), 64)
        }));
        assert!(
            truncated_panic.is_err(),
            "output_bounded must panic rather than silently return truncated bytes"
        );

        let incomplete = RawRun {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_open: true,
            stderr_open: false,
            stdout_truncated: 0,
            stderr_truncated: 0,
            timed_out: false,
            elapsed: Duration::from_millis(1),
        };
        let incomplete_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            output_from_raw(incomplete, Duration::from_secs(10), MAX_DRAIN_BYTES)
        }));
        assert!(
            incomplete_panic.is_err(),
            "output_bounded must panic rather than silently return an incomplete detached capture"
        );
    }

    #[test]
    fn panic_during_drain_startup_kills_and_reaps_child() {
        use std::os::fd::AsRawFd;
        use std::sync::atomic::{AtomicI32, Ordering};

        let spawned_pid = Arc::new(AtomicI32::new(0));
        let pid_sink = Arc::clone(&spawned_pid);

        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo $$; exec sleep 60"]);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = spawn_bounded_with(
                &mut cmd,
                Stdio::null(),
                move |mut pipe, notifier, bit| {
                    // Read the child's pid line before starting the second drain.
                    let mut buf = [0u8; 32];
                    let n = pipe.read(&mut buf).expect("read child pid");
                    let text = std::str::from_utf8(&buf[..n]).expect("utf8 pid");
                    let pid: i32 = text.trim().parse().expect("parse child pid");
                    pid_sink.store(pid, Ordering::SeqCst);
                    let _ = pipe.as_raw_fd();
                    Drain::start(pipe, notifier, bit)
                },
                |_stderr, _notifier, _bit| panic!("simulated stderr drain startup failure"),
            );
        }));
        assert!(
            result.is_err(),
            "simulated drain startup failure must unwind"
        );

        let pid = spawned_pid.load(Ordering::SeqCst);
        assert!(pid > 0, "expected child pid to be recorded before unwind");
        let pid = rustix::process::Pid::from_raw(pid).expect("positive pid");
        assert_eq!(
            rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG).err(),
            Some(rustix::io::Errno::CHILD),
            "child must be killed and reaped when drain startup unwinds"
        );
    }

    #[test]
    fn output_bounded_preserves_raw_non_utf8_bytes_without_synthetic_stderr() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf '\\377\\000\\376'; printf '\\200\\201' >&2"]);
        let output = output_bounded(&mut cmd, Duration::from_secs(10));
        assert!(output.status.success());
        assert_eq!(output.stdout, b"\xff\x00\xfe");
        assert_eq!(output.stderr, b"\x80\x81");
    }

    /// Input reaches the child, stdin stays open while the child waits for
    /// more, and `close_stdin` gives it end of input.
    #[test]
    fn open_stdin_delivers_input_then_eof_on_close() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "read first; echo got:$first; cat; echo eof"]);
        let mut child = spawn_bounded_with_input(&mut cmd, b"hello\n");
        // Still waiting for more input: it has not reached EOF on its own.
        std::thread::sleep(Duration::from_millis(300));
        assert!(!child.try_exited(), "stdin must stay open until closed");
        child.close_stdin();
        let run = child.wait(Duration::from_secs(20));
        assert!(!run.timed_out, "{}", run.stderr);
        assert_eq!(run.stdout, "got:hello\neof\n");
    }

    /// Input larger than the pipe, to a child that never reads, does not stall
    /// the caller past its wall.
    #[test]
    fn unread_input_cannot_stall_past_the_wall() {
        let mut cmd = Command::new("sleep");
        cmd.arg("60");
        let start = Instant::now();
        let child = spawn_bounded_with_input(&mut cmd, &vec![b'x'; 1 << 20]);
        let run = child.wait(Duration::from_millis(300));
        assert!(run.timed_out);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "took {:?}",
            start.elapsed()
        );
    }
}
