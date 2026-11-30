//! Differential: `run_erl`'s full command grammar against pinned OTP 29.
//!
//! ## What this lane pins
//!
//! DREAM's `run_erl` compatibility entry previously accepted exactly one
//! shape -- `run_erl -daemon PIPE_DIR/ LOG_DIR COMMAND` -- because that is
//! what a generated Elixir release `daemon` command emits. `run_erl` itself
//! has two independent dimensions:
//!
//! * `-daemon` or not. Without it `run_erl` stays in the foreground and the
//!   caller blocks until the supervised program is gone (run_erl.c:265-270).
//! * a first operand ending in `/`, which selects the next free
//!   `erlang.pipe.<N>` in that directory, or any other first operand, which
//!   is an explicit pipe base name used verbatim (run_erl.c:330-388).
//!
//! Every combination is run twice -- once on the pinned OTP `run_erl`, once
//! on DREAM's -- and the observations must match. OTP is the oracle (ADR
//! 0008).
//!
//! The observations are the operator-visible surface: the usage text and its
//! exit status, the FIFO names that appear while the supervised command runs,
//! the rotating log's bytes, the refusal when an explicit pipe is already
//! owned, and the exit status a foreground `run_erl` reports when the
//! supervised program exits.
//!
//! ## Known, deliberate divergence
//!
//! `run_erl`'s `error_logf` prefixes non-daemon diagnostics with a
//! `run_erl.c` `__LINE__` value. DREAM has no such line to name, so the
//! prefix is compared structurally (program name, pid, timestamp) and the
//! diagnostic sentence is compared exactly.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The supervised command's marker output. Distinctive enough that a partial
/// log still shows whether the command ran.
const PAYLOAD: &str = "RUNERL-PROBE-PAYLOAD";

/// How long a probe waits for a FIFO or a log line to appear.
const SETTLE: Duration = Duration::from_secs(20);

/// The wall for one launcher invocation, killed with its process group at the
/// bound. Shorter than [`SURVIVOR`]: a launcher that waits for the survivor is
/// killed and reported as outliving its wall, rather than passing late.
const LAUNCH_WALL: Duration = Duration::from_secs(10);

/// How long the process left behind by the outliving-grandchild case holds the
/// PTY slave open. Long enough that waiting for it is unmistakable, short
/// enough that a failing run does not leave it around.
const SURVIVOR: Duration = Duration::from_secs(15);

#[test]
fn run_erl_grammar_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let otp_run_erl = support::tool_bin(&otp_root, "run_erl");

    let work = support::tempdir("run-erl-forms");
    let dream_entries = work.join("dream-bin");
    std::fs::create_dir(&dream_entries).expect("create DREAM entry directory");
    let dream_run_erl = dream_entries.join("run_erl");
    std::os::unix::fs::symlink(support::dream_bin(), &dream_run_erl)
        .expect("create DREAM run_erl entry");

    let otp = probe(&otp_run_erl, &work.join("otp"));
    let dream = probe(&dream_run_erl, &work.join("dream"));

    // A probe that observed nothing means the harness broke, not that the two
    // implementations agree.
    assert!(
        otp.len() > 8,
        "the OTP oracle produced too few observations: {otp:#?}"
    );
    assert_eq!(
        dream, otp,
        "DREAM's run_erl grammar must match OTP 29.\nDREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}

/// Exercise every `run_erl` form under `root` and return the observations.
fn probe(run_erl: &Path, root: &Path) -> BTreeMap<String, String> {
    let mut seen = BTreeMap::new();
    std::fs::create_dir_all(root).expect("create probe root");

    // -- usage --
    //
    // run_erl.c:255-258 prints the usage and exits 1 for fewer than three
    // operands. The `-daemon` prefix does not change that.
    let case = probe_dir(root, "usage-one-operand");
    let out = Command::new(run_erl)
        .arg(with_slash(&case.join("pipes")))
        .expect_output("run run_erl with one operand");
    seen.insert("usage-one-operand.status".into(), status_code(&out.status));
    seen.insert(
        "usage-one-operand.stderr".into(),
        normalize(&out.stderr, run_erl, &case),
    );

    let case = probe_dir(root, "usage-no-command");
    let out = Command::new(run_erl)
        .arg(with_slash(&case.join("pipes")))
        .arg(case.join("log"))
        .expect_output("run run_erl without a command");
    seen.insert("usage-no-command.status".into(), status_code(&out.status));
    seen.insert(
        "usage-no-command.stderr".into(),
        normalize(&out.stderr, run_erl, &case),
    );

    // -- foreground, directory form --
    //
    // The supervised command records the pipe directory's contents while the
    // FIFOs are live; `run_erl` unlinks them on the way out, so this is the
    // only moment the allocated names are observable.
    let case = probe_dir(root, "foreground-directory");
    let listing = case.join("listing");
    let out = Command::new(run_erl)
        .arg(with_slash(&case.join("pipes")))
        .arg(case.join("log"))
        .arg(listing_command(&case.join("pipes"), &listing))
        .expect_output("run a foreground directory-form run_erl");
    seen.insert(
        "foreground-directory.status".into(),
        status_code(&out.status),
    );
    seen.insert(
        "foreground-directory.diagnostic".into(),
        diagnostic(&out.stderr),
    );
    seen.insert("foreground-directory.pipes".into(), read_listing(&listing));
    seen.insert(
        "foreground-directory.log".into(),
        read_log(&case.join("log")),
    );
    seen.insert(
        "foreground-directory.pipes-after".into(),
        directory_listing(&case.join("pipes")),
    );

    // -- foreground, explicit pipe name --
    let case = probe_dir(root, "foreground-named");
    let listing = case.join("listing");
    let out = Command::new(run_erl)
        .arg(case.join("pipes").join("custom"))
        .arg(case.join("log"))
        .arg(listing_command(&case.join("pipes"), &listing))
        .expect_output("run a foreground named-pipe run_erl");
    seen.insert("foreground-named.status".into(), status_code(&out.status));
    seen.insert("foreground-named.pipes".into(), read_listing(&listing));
    seen.insert("foreground-named.log".into(), read_log(&case.join("log")));
    seen.insert(
        "foreground-named.pipes-after".into(),
        directory_listing(&case.join("pipes")),
    );

    // -- foreground, a command that leaves a process behind --
    //
    // The command finishes but a process it started is still holding the PTY
    // slave. A PTY master reports end-of-file only once the LAST slave
    // descriptor closes, so anything that waits for the master to hang up is
    // waiting on the survivor rather than on the VM.
    //
    // The two implementations reach the same answer by different routes, which
    // is the reason this case is worth pinning. OTP makes the supervised
    // command itself the session leader and gives it the terminal
    // (run_erl.c:415-421 `setsid()`, then `ioctl(sfd, TIOCSCTTY)` at :444), so
    // the command's exit hangs the terminal up and the survivor's descriptors
    // go with it. DREAM puts the controlling terminal on the supervisor
    // instead, so the command's exit hangs nothing up and the supervisor has to
    // stop on the child's exit rather than on the master's end-of-file. Both
    // must still answer `Erlang closed the connection.`, exit 1, deliver what
    // the command printed, and remove the FIFO pair.
    //
    // A regression shows up as a hang rather than a diff, which is why
    // `pipe_to.rs` also carries a bounded unit test over the same seam. This
    // case is the OTP-anchored half: only it says DREAM's answer is OTP's.
    //
    // The survivor is a plain background job. Shapes that also ignore the
    // hangup (`trap "" HUP`) are NOT usable here: OTP's own answer on those
    // flips between an immediate exit and a five-second `alarm(5)` death that
    // orphans the FIFO pair, measured 3 of 5 runs one way against the pinned
    // OTP, so no fixed expectation exists to assert.
    //
    // The survivor's lifetime is what makes the timing observation below a
    // real one. A supervisor that waits for the master to hang up waits
    // exactly `SURVIVOR` and then produces the SAME status, log, and empty
    // pipe directory as one that does not wait, so every other observation
    // here agrees whether or not the bug is present. Only "did it come back
    // before the survivor exited" separates them.
    let case = probe_dir(root, "foreground-outliving-grandchild");
    let started = Instant::now();
    let out = Command::new(run_erl)
        .arg(with_slash(&case.join("pipes")))
        .arg(case.join("log"))
        .arg(format!(
            "echo {PAYLOAD}; sleep {} & exit 0",
            SURVIVOR.as_secs()
        ))
        .expect_output("run a foreground run_erl whose command leaves a process behind");
    let elapsed = started.elapsed();
    // Bucketed, not a latency assertion: OTP answers in ~0.0s and DREAM in
    // ~0.1s against a 15-second survivor, so half its lifetime is a decision
    // boundary with two orders of magnitude of headroom on both sides. Each
    // launcher must be on the early side: comparing the two would let equal
    // late answers agree.
    assert!(
        elapsed * 2 < SURVIVOR,
        "run_erl took {elapsed:?} to return although its command had exited; it must not \
         wait for the {SURVIVOR:?} survivor holding the terminal"
    );
    seen.insert(
        "foreground-outliving-grandchild.status".into(),
        status_code(&out.status),
    );
    seen.insert(
        "foreground-outliving-grandchild.diagnostic".into(),
        diagnostic(&out.stderr),
    );
    // What the command printed before exiting must still reach the log.
    seen.insert(
        "foreground-outliving-grandchild.log".into(),
        read_log(&case.join("log")),
    );
    // And the FIFO pair must be gone: a supervisor still parked on the PTY
    // never reaches its own cleanup.
    seen.insert(
        "foreground-outliving-grandchild.pipes-after".into(),
        directory_listing(&case.join("pipes")),
    );

    // -- an explicit pipe name that is already owned --
    //
    // run_erl.c:377-383: the directory form moves to the next number, but an
    // explicit name has nowhere to go, so run_erl refuses on stderr and exits.
    let case = probe_dir(root, "named-already-running");
    let pipe = case.join("pipes").join("busy");
    // The holder's own command reports that it is running, which happens only
    // after run_erl has created and opened the FIFO pair. It then waits for a
    // release file (bounded to 30s) so it can be ended and reaped in order.
    let started = case.join("holder-started");
    let release = case.join("holder-release");
    let _release_on_exit = CreateOnDrop(release.clone());
    let holder = support::spawn_bounded(
        Command::new(run_erl)
            .arg(&pipe)
            .arg(case.join("log"))
            .arg(format!(
                "touch {}; i=0; while [ ! -e {} ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done",
                shell_quote(&started),
                shell_quote(&release)
            )),
    );
    assert!(
        wait_for(|| started.exists()),
        "the pipe holder's command never started under {}",
        case.display()
    );
    let out = Command::new(run_erl)
        .arg(&pipe)
        .arg(case.join("log"))
        .arg("echo second")
        .expect_output("run a second run_erl on an owned pipe");
    // Release the holder and reap its launcher; its supervisor ends with its
    // command, so nothing outlives the case.
    std::fs::write(&release, "").expect("release the pipe holder");
    let holder = holder.wait(LAUNCH_WALL);
    assert!(
        !holder.timed_out,
        "the pipe holder outlived its release: {}",
        holder.combined()
    );
    seen.insert(
        "named-already-running.status".into(),
        status_code(&out.status),
    );
    let refusal = normalize(&out.stderr, run_erl, &case);
    assert!(
        refusal.contains("Erlang already running on pipe "),
        "the second run_erl must refuse the owned pipe; stderr: {refusal}"
    );
    seen.insert("named-already-running.stderr".into(), refusal);
    // The refused run must not have opened the rotating log.
    seen.insert(
        "named-already-running.log-generations".into(),
        directory_listing(&case.join("log")),
    );

    // -- detached, explicit pipe name --
    //
    // `-daemon` returns immediately; the supervised command keeps running.
    let case = probe_dir(root, "daemon-named");
    let listing = case.join("listing");
    let out = Command::new(run_erl)
        .arg("-daemon")
        .arg(case.join("pipes").join("detached"))
        .arg(case.join("log"))
        .arg(listing_command(&case.join("pipes"), &listing))
        .expect_output("run a detached named-pipe run_erl");
    seen.insert("daemon-named.status".into(), status_code(&out.status));
    seen.insert("daemon-named.stderr".into(), out.stderr.trim().to_owned());
    wait_for_payload(&case);
    seen.insert("daemon-named.pipes".into(), read_listing(&listing));

    // -- detached, directory form: the shape a generated release emits --
    let case = probe_dir(root, "daemon-directory");
    let listing = case.join("listing");
    let out = Command::new(run_erl)
        .arg("-daemon")
        .arg(with_slash(&case.join("pipes")))
        .arg(case.join("log"))
        .arg(listing_command(&case.join("pipes"), &listing))
        .expect_output("run a detached directory-form run_erl");
    seen.insert("daemon-directory.status".into(), status_code(&out.status));
    wait_for_payload(&case);
    seen.insert("daemon-directory.pipes".into(), read_listing(&listing));

    seen
}

/// Wait until the detached command's payload is in the case's log; a launcher
/// whose command never ran fails here rather than matching the other's miss.
fn wait_for_payload(case: &Path) {
    assert!(
        wait_for(|| read_log(&case.join("log")).contains(PAYLOAD)),
        "the detached command never logged its payload under {}",
        case.display()
    );
}

/// Creates its file when dropped, so a holder waiting for it is released even
/// when the probe panics first.
struct CreateOnDrop(PathBuf);

impl Drop for CreateOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "");
    }
}

/// A `sh` command that records the pipe directory, then emits the payload.
fn listing_command(pipes: &Path, listing: &Path) -> String {
    format!(
        "ls {} > {}; echo {PAYLOAD}",
        shell_quote(pipes),
        shell_quote(listing)
    )
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// A per-case directory with the `pipes` and `log` trees `run_erl` expects.
///
/// OTP's `run_erl` does not create either one, so the probe does.
fn probe_dir(root: &Path, label: &str) -> PathBuf {
    let case = root.join(label);
    std::fs::create_dir_all(case.join("pipes")).expect("create case pipe directory");
    std::fs::create_dir_all(case.join("log")).expect("create case log directory");
    case
}

/// `run_erl` chooses the directory form on a trailing `/` in the raw operand,
/// which `Path` will not preserve on its own.
fn with_slash(path: &Path) -> String {
    format!("{}/", path.display())
}

fn status_code(status: &std::process::ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => code.to_string(),
        (None, Some(signal)) => format!("signal {signal}"),
        (None, None) => format!("{status:?}"),
    }
}

/// The diagnostic sentence from a non-daemon `run_erl`, without the leading
/// `error_logf` header (program, `__LINE__`, pid, timestamp).
///
/// OTP writes the header and then the body (run_erl.c `error_logf`, whose
/// `ctime` stamp ends in a newline), so the header is a line of its own. Only
/// a first line of exactly that shape is dropped; every later line is body.
fn diagnostic(stderr: &str) -> String {
    let mut lines = stderr.lines().peekable();
    if lines.peek().is_some_and(|line| is_error_header(line)) {
        lines.next();
    }
    lines
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `run_erl[:<line>] [<pid>] <ctime stamp>`, e.g.
/// `run_erl:381 [42] Mon Nov 30 12:00:00 2026`.
fn is_error_header(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("run_erl") else {
        return false;
    };
    let rest = match rest.strip_prefix(':') {
        Some(after) => after.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => rest,
    };
    let Some((pid, stamp)) = rest
        .strip_prefix(" [")
        .and_then(|after| after.split_once("] "))
    else {
        return false;
    };
    // `Www Mmm dd hh:mm:ss yyyy`, with a blank-padded day counting as one field.
    let fields: Vec<&str> = stamp.split_whitespace().collect();
    let [weekday, month, day, time, year] = fields[..] else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && weekday.len() == 3
        && month.len() == 3
        && day.bytes().all(|b| b.is_ascii_digit())
        && time.split(':').count() == 3
        && year.len() == 4
        && year.bytes().all(|b| b.is_ascii_digit())
}

/// Replace run-specific paths so two implementations' texts are comparable.
fn normalize(text: &str, run_erl: &Path, case: &Path) -> String {
    text.replace(&run_erl.display().to_string(), "<run_erl>")
        .replace(&case.display().to_string(), "<case>")
}

fn read_listing(listing: &Path) -> String {
    let text = std::fs::read_to_string(listing)
        .unwrap_or_else(|error| panic!("read the listing {}: {error}", listing.display()));
    let mut names: Vec<String> = text.lines().map(str::to_owned).collect();
    names.sort();
    names.join(",")
}

fn directory_listing(directory: &Path) -> String {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return "<absent>".to_owned();
        }
        Err(error) => panic!("list {}: {error}", directory.display()),
    };
    let mut names: Vec<String> = entries
        .map(|entry| {
            entry
                .unwrap_or_else(|error| panic!("read an entry of {}: {error}", directory.display()))
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names.join(",")
}

/// The first rotating log generation, with its `LOGGING STARTED` timestamp
/// replaced. That stamp is `strftime` output and differs between two runs of
/// the same implementation, let alone two implementations.
fn read_log(log_dir: &Path) -> String {
    let raw = std::fs::read_to_string(log_dir.join("erlang.log.1")).unwrap_or_default();
    raw.lines()
        .map(|line| {
            if line.starts_with("===== LOGGING STARTED ") {
                "===== LOGGING STARTED <stamp>"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    ready()
}

/// A launcher run bounded by [`LAUNCH_WALL`] in its own process group, so the
/// probe reads as a list of cases rather than a list of error handlers. A
/// launcher that outlives the wall fails with the case's label.
trait ProbeCommand {
    fn expect_output(&mut self, label: &str) -> support::Run;
}

impl ProbeCommand for Command {
    fn expect_output(&mut self, label: &str) -> support::Run {
        let run = support::spawn_bounded(self).wait(LAUNCH_WALL);
        assert!(
            !run.timed_out,
            "{label}: outlived {LAUNCH_WALL:?} and was killed:\n{}",
            run.combined()
        );
        assert!(
            !run.stderr.contains("[bounded:"),
            "{label}: output capture was incomplete:\n{}",
            run.combined()
        );
        run
    }
}
