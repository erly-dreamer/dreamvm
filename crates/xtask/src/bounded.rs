//! Bounded child-process execution: wall-clock and resident-memory ceilings with captured output.

use std::process::Command;

#[derive(Debug)]
pub(crate) enum BoundedCommandError {
    Io(std::io::Error),
    TimedOut {
        timeout: std::time::Duration,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// The child's resident set crossed [`RSS_CEILING_KIB`] and it was killed.
    ///
    /// A wall-clock bound does not catch a runaway allocation: the run is
    /// making progress right up until the kernel intervenes. On 2026-08-10 a
    /// single `dreamvm` reached 216 GB resident on a 219 GB host under
    /// `logger_std_h_SUITE`, and the OOM killer took the whole session with
    /// it -- four agent lanes and an unfinished harvest. Killing one suite is
    /// strictly better than losing the host, and a named failure is evidence
    /// where an OOM is a mystery.
    OutOfMemory {
        peak_kib: u64,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
}

/// Resident-set ceiling for a bounded child, in KiB.
///
/// Deliberately far above any healthy suite and far below a host's memory: the
/// point is to separate "this workload is large" from "this workload does not
/// stop". 16 GiB is roughly two orders of magnitude above what a corpus suite
/// actually uses and an order of magnitude below the smallest host anyone runs
/// this on, so it cannot fire on ordinary work and cannot fail to fire on a
/// runaway.
const RSS_CEILING_KIB: u64 = 16 * 1024 * 1024;

/// The child's current resident set, in KiB, from `/proc/<pid>/statm`.
///
/// Linux-only by construction; anywhere else this returns `None` and the
/// ceiling is simply not enforced, which is the pre-existing behaviour rather
/// than a new failure mode.
fn resident_kib(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    // Field 2 is resident pages. Pages, not bytes -- reading it as bytes
    // under-reports by the page size and would never trip the ceiling.
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages.saturating_mul(4))
}

impl BoundedCommandError {
    /// Whatever the child had written before it was stopped.
    ///
    /// A killed run is not a run that produced nothing: a test driver writes
    /// its per-case progress as it goes, so the output captured up to the kill
    /// is exactly the prefix that did complete. Callers that record results
    /// keep it rather than discarding a partial measurement.
    ///
    /// An I/O failure is the harness losing the child rather than the child
    /// saying something, so there is nothing to recover.
    pub(crate) fn captured_output(&self) -> String {
        match self {
            Self::Io(_) => String::new(),
            Self::TimedOut { stdout, stderr, .. } | Self::OutOfMemory { stdout, stderr, .. } => {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(stdout),
                    String::from_utf8_lossy(stderr)
                )
            }
        }
    }
}

impl std::fmt::Display for BoundedCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(source) => source.fmt(formatter),
            Self::TimedOut {
                timeout,
                stdout,
                stderr,
            } => write!(
                formatter,
                "timed out after {timeout:?}:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(stdout),
                String::from_utf8_lossy(stderr)
            ),
            Self::OutOfMemory {
                peak_kib,
                stdout,
                stderr,
            } => write!(
                formatter,
                "killed after its resident set reached {} MiB (ceiling {} MiB): a run that grows \
                 without bound is a defect in what is being run, not a slow run\nstdout:\n{}\n\
                 stderr:\n{}",
                peak_kib / 1024,
                RSS_CEILING_KIB / 1024,
                String::from_utf8_lossy(stdout),
                String::from_utf8_lossy(stderr)
            ),
        }
    }
}

impl From<std::io::Error> for BoundedCommandError {
    fn from(source: std::io::Error) -> Self {
        Self::Io(source)
    }
}

fn collect_bounded_output(mut file: std::fs::File) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek};

    file.seek(std::io::SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// How [`poll_until_stopped`] ended.
#[derive(Default)]
struct PollOutcome {
    timed_out: bool,
    peak_kib: u64,
    out_of_memory: bool,
    poll_error: Option<std::io::Error>,
}

/// Watch `child` until it exits, crosses a ceiling, or the deadline passes.
///
/// Never reaps: the exited leader stays a zombie, so its pid and the group id
/// stay ours until `SupervisedChild::finish` has signalled and deregistered
/// the group. Whatever ended the wait, the group has either exited or been
/// killed by the time this returns.
fn poll_until_stopped(
    child: &mut crate::reaper::SupervisedChild,
    timeout: std::time::Duration,
) -> PollOutcome {
    let deadline = std::time::Instant::now() + timeout;
    let mut outcome = PollOutcome::default();
    loop {
        match child.exited() {
            Ok(true) => break,
            Ok(false) => {
                // Sampled on the same 10 ms tick as the deadline check. A
                // runaway allocation takes seconds to reach the ceiling, so
                // sampling cannot miss it, and reading one small proc file per
                // tick costs nothing next to running a BEAM suite.
                if let Some(kib) = resident_kib(child.id()) {
                    outcome.peak_kib = outcome.peak_kib.max(kib);
                    if kib > RSS_CEILING_KIB {
                        outcome.out_of_memory = true;
                        child.kill_group();
                        break;
                    }
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    outcome.timed_out = true;
                    child.kill_group();
                    break;
                }
                std::thread::sleep(
                    deadline
                        .saturating_duration_since(now)
                        .min(std::time::Duration::from_millis(10)),
                );
            }
            Err(source) => {
                outcome.poll_error = Some(source);
                child.kill_group();
                break;
            }
        }
    }
    outcome
}

pub(crate) fn run_command_bounded(
    command: &mut Command,
    timeout: std::time::Duration,
) -> Result<std::process::Output, BoundedCommandError> {
    let stdout_file = tempfile::tempfile()?;
    let stderr_file = tempfile::tempfile()?;
    // Supervised, not a plain `Child`: the bounded command here is usually an
    // escript that starts one or more BEAM emulators, and `Child::kill`
    // signals the escript alone. Killing the whole process GROUP is what stops
    // a timed-out suite leaving an emulator spinning a core behind it. The
    // guard also covers the paths that never reach the loop's end -- the `?`
    // on the output reads below, and a panic anywhere in this function.
    let mut child = crate::reaper::SupervisedChild::spawn(
        command
            // Null, not inherited. A child in its own process group is a
            // BACKGROUND group as far as the terminal is concerned, and a
            // background read from the tty raises `SIGTTIN` and stops the
            // process -- a hang where there used to be none. Every bounded
            // command here is a batch run that has no business reading a
            // terminal, so EOF is what it should see.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(stdout_file.try_clone()?))
            .stderr(std::process::Stdio::from(stderr_file.try_clone()?)),
    )?;

    let PollOutcome {
        timed_out,
        peak_kib,
        out_of_memory,
        poll_error,
    } = poll_until_stopped(&mut child, timeout);

    // Kills whatever is left in the group before reaping, so a child that
    // exited cleanly while its own children did not still cannot leak them.
    let status = child.finish();
    let stdout = collect_bounded_output(stdout_file)?;
    let stderr = collect_bounded_output(stderr_file)?;
    if let Some(source) = poll_error {
        return Err(BoundedCommandError::Io(source));
    }
    let status = status?;
    if out_of_memory {
        return Err(BoundedCommandError::OutOfMemory {
            peak_kib,
            stdout,
            stderr,
        });
    }
    if timed_out {
        return Err(BoundedCommandError::TimedOut {
            timeout,
            stdout,
            stderr,
        });
    }

    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The polling loop must observe an exit without reaping it: the leader's
    /// pid is the group id the registry still holds, and a reaped pid can be
    /// recycled before `finish` signals the group.
    #[cfg(target_os = "linux")]
    #[test]
    fn polling_an_exited_child_leaves_it_unreaped_and_registered() {
        let mut child = crate::reaper::SupervisedChild::spawn(
            Command::new("true").stdout(std::process::Stdio::null()),
        )
        .expect("spawn true");
        let pid = child.id();

        let outcome = poll_until_stopped(&mut child, std::time::Duration::from_secs(10));
        assert!(!outcome.timed_out && outcome.poll_error.is_none());

        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .expect("the exited leader must still be a zombie, not reaped");
        let after_comm = &stat[stat.rfind(')').expect("comm") + 1..];
        assert!(after_comm.trim_start().starts_with('Z'), "{stat}");
        assert!(crate::reaper::group_is_registered(pid));

        child.finish().expect("reap");
        assert!(!crate::reaper::group_is_registered(pid));
        assert!(std::fs::metadata(format!("/proc/{pid}")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn bounded_command_captures_completed_output() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf stdout; printf stderr >&2"]);

        let output = run_command_bounded(&mut command, std::time::Duration::from_secs(1))
            .expect("short child must finish before the deadline");

        assert!(output.status.success());
        assert_eq!(output.stdout, b"stdout");
        assert_eq!(output.stderr, b"stderr");
    }

    #[cfg(unix)]
    #[test]
    fn bounded_command_kills_reaps_and_captures_timed_out_output() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf stdout; printf stderr >&2; while :; do :; done",
        ]);

        match run_command_bounded(&mut command, std::time::Duration::from_millis(25)) {
            Err(BoundedCommandError::TimedOut { stdout, stderr, .. }) => {
                assert_eq!(stdout, b"stdout");
                assert_eq!(stderr, b"stderr");
            }
            result => panic!("busy child must time out with captured output: {result:?}"),
        }
    }
}
