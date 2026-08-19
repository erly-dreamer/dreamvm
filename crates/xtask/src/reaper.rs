//! Kill what this process started, including when this process is killed.
//!
//! `std::process::Child` does not kill on drop and a Rust process has no
//! default handler that reaps its children, so an interrupted `xtask` leaves
//! its whole descendant tree running. That is not a tidiness problem. A corpus
//! harvest starts BEAM emulators that spin a core apiece: on 2026-08-19 an
//! interrupted regen left a `dreamvm` escript at 96% CPU for 53 minutes and
//! `run_erl` / distribution emulators up to 4.7 hours old, and killing them
//! took host load from 85 to 22. Every lane measuring on that host during
//! those hours attributed the contention to real work.
//!
//! Four mechanisms, because no single one covers every way a child escapes:
//!
//! 1. [`SupervisedChild`] puts each child in its OWN process group and kills
//!    the group, so a child's own children die with it. `Child::kill` signals
//!    one pid; an escript that has already started an emulator is exactly the
//!    case where that is not enough.
//! 2. [`install`] handles `SIGINT` / `SIGTERM` / `SIGHUP` and reaps every
//!    supervised group plus every `/proc` descendant before exiting. A
//!    backgrounded `cargo xtask ...` really is this process -- `cargo run`
//!    exec-replaces itself with the binary -- so the pid a developer was
//!    handed is the one this handler is armed on.
//! 3. A parent-death watchdog, for the invocations where no signal arrives
//!    here at all. A `just` recipe is `just` -> a generated `bash` ->
//!    `cargo xtask`, so killing the pid the launcher printed leaves this
//!    process running with a new parent. Noticing that turns an orphaning into
//!    a shutdown.
//! 4. [`orphans_under`] finds leftovers by their WORK DIRECTORY rather than by
//!    parentage, which is the only thing that still identifies a process that
//!    called `setsid` (`run_erl`, `erl -detached`) and was reparented away.
//!
//! What is deliberately not covered: `SIGKILL` of `xtask` itself. Nothing a
//! process can install survives that, and closing it would need
//! `PR_SET_PDEATHSIG` through an `unsafe` `pre_exec` hook, which the workspace
//! forbids. The work-directory scan in (4) is the recovery path for that case.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Mutex, OnceLock};

/// Process groups of live [`SupervisedChild`]ren, for the signal handler.
///
/// A registry rather than a handle list because the handler runs on its own
/// thread while the owners are blocked in `wait`: it needs the identifiers, not
/// the `Child`s, and a process group id is enough to kill a whole subtree.
fn live_groups() -> &'static Mutex<BTreeSet<i32>> {
    static GROUPS: OnceLock<Mutex<BTreeSet<i32>>> = OnceLock::new();
    GROUPS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// A child whose descendants die when it does.
///
/// Spawned into its own process group, registered for the signal handler, and
/// killed as a GROUP on drop. The group kill is what makes this different from
/// a plain `Child`: the corpus harness spawns an escript that starts one or
/// more emulators, and signalling the escript alone leaves the emulators.
pub(crate) struct SupervisedChild {
    child: Child,
    /// The child's process group, which equals its pid because it was spawned
    /// with `process_group(0)`.
    pgid: i32,
    /// Whether the group has been killed and the child reaped.
    ///
    /// Guards against signalling a pgid after the leader's pid has been freed
    /// and could name something else.
    finished: bool,
}

impl SupervisedChild {
    /// Spawn `command` into its own process group.
    ///
    /// The caller keeps the returned guard for as long as the child should
    /// live; dropping it kills the group.
    pub(crate) fn spawn(command: &mut Command) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // 0 means "a new group whose id is the child's pid". Every
            // descendant inherits it unless it explicitly calls `setsid`, so
            // one `killpg` reaches the whole subtree.
            command.process_group(0);
        }
        let child = command.spawn()?;
        let pgid = i32::try_from(child.id()).unwrap_or(0);
        if pgid > 0 {
            live_groups().lock().expect("group registry").insert(pgid);
        }
        Ok(Self {
            child,
            pgid,
            finished: false,
        })
    }

    /// The child's own pid, for `/proc` sampling.
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }

    /// As [`Child::try_wait`].
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Kill the child's whole process group.
    ///
    /// Does not reap: callers that need the exit status call [`Self::finish`]
    /// afterwards, and the timeout path wants to read what the child had
    /// written before it went.
    ///
    /// Infallible by design. The only failure a group kill can report is that
    /// the group is already gone, which is the outcome the caller wanted.
    pub(crate) fn kill_group(&mut self) {
        kill_group(self.pgid);
    }

    /// Kill anything left in the group, then reap the child.
    ///
    /// The kill comes FIRST even when the child has already exited. A group
    /// member outliving its leader is a leak by definition, and while the
    /// leader is still a zombie its pid -- and therefore the group id -- cannot
    /// have been reused by an unrelated process.
    pub(crate) fn finish(&mut self) -> std::io::Result<ExitStatus> {
        kill_group(self.pgid);
        let status = self.child.wait();
        self.release();
        status
    }

    /// Deregister the group and mark it dealt with.
    fn release(&mut self) {
        if !self.finished {
            self.finished = true;
            if self.pgid > 0 {
                live_groups()
                    .lock()
                    .expect("group registry")
                    .remove(&self.pgid);
            }
        }
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        if !self.finished {
            kill_group(self.pgid);
            let _ = self.child.wait();
            self.release();
        }
    }
}

/// `SIGKILL` every member of `pgid`, ignoring a group that is already gone.
fn kill_group(pgid: i32) {
    #[cfg(unix)]
    {
        if let Some(pid) = rustix::process::Pid::from_raw(pgid) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pgid;
}

/// `SIGKILL` one process, ignoring a pid that is already gone.
fn kill_pid(pid: i32) {
    #[cfg(unix)]
    {
        if let Some(pid) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Reap every supervised group and every `/proc` descendant of this process.
///
/// Returns how many processes were signalled, which is what the interrupt
/// notice reports: a number is the difference between "it stopped" and "it
/// stopped and took its emulators with it".
pub(crate) fn reap_everything() -> usize {
    // Collected BEFORE anything is killed, while the parent links still
    // describe the tree. Killing first would reparent the survivors to init
    // and make the rest of the walk find nothing.
    let descendants = descendants_of(std::process::id());

    let groups: Vec<i32> = live_groups()
        .lock()
        .expect("group registry")
        .iter()
        .copied()
        .collect();
    for pgid in &groups {
        kill_group(*pgid);
    }

    let mut signalled: BTreeSet<i32> = groups.into_iter().collect();
    for pid in descendants {
        if signalled.insert(pid) {
            kill_pid(pid);
        }
    }
    signalled.len()
}

/// How often the watchdog asks whether its parent is still there.
///
/// Half a second: a suite runs for minutes, so the sampling cost is nothing,
/// and half a second of extra emulator time is not what anyone is measuring.
const PARENT_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// Install the interrupt reaper. Idempotent; call once from `main`.
///
/// Two threads. One handles `SIGINT`, `SIGTERM` and `SIGHUP`, kills the child
/// tree, and exits `128 + signo` -- the shell's own convention for a signalled
/// process, so callers that inspect exit codes see no change. The other
/// watches for the parent going away, which is what actually happens when
/// someone kills a backgrounded `cargo xtask` by the pid they were given.
pub(crate) fn install() {
    #[cfg(unix)]
    {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            match signal_hook::iterator::Signals::new([
                signal_hook::consts::SIGINT,
                signal_hook::consts::SIGTERM,
                signal_hook::consts::SIGHUP,
            ]) {
                Ok(mut signals) => {
                    std::thread::spawn(move || {
                        let Some(signo) = signals.forever().next() else {
                            return;
                        };
                        let killed = reap_everything();
                        eprintln!(
                            "\nxtask: interrupted (signal {signo}); killed {killed} child \
                             process(es) so nothing outlives this run"
                        );
                        std::process::exit(128 + signo);
                    });
                }
                // A harness that cannot install a handler still has to run.
                // Say so once rather than failing the command: the fallback is
                // the pre-existing behaviour, and the notice is what stops a
                // later leak being a mystery.
                Err(error) => {
                    eprintln!("xtask: could not install the interrupt reaper ({error})");
                }
            }
            watch_for_a_dead_parent();
        });
    }
}

/// Exit, reaping, when this process is orphaned.
///
/// Compares the parent against a recorded one rather than against `1`: an
/// orphan is adopted by init OR by the nearest subreaper -- a systemd user
/// manager, a container init -- so "my parent is pid 1" is not the same
/// question as "my parent went away", and only the second one is true here.
///
/// The baseline is taken on the FIRST POLL rather than at startup. A launcher
/// that hands back a pid and exits immediately would otherwise be recorded as
/// the parent, and its ordinary exit read as this process being orphaned,
/// which would abort a healthy harvest. Sampling once the run is under way
/// means the parent recorded is one that intends to wait for it.
///
/// Nothing to do when there is no parent to lose.
#[cfg(unix)]
fn watch_for_a_dead_parent() {
    std::thread::spawn(move || {
        std::thread::sleep(PARENT_POLL);
        let Some(original) = parent_of(i32::try_from(std::process::id()).unwrap_or(0)) else {
            return;
        };
        loop {
            std::thread::sleep(PARENT_POLL);
            if parent_of(i32::try_from(std::process::id()).unwrap_or(0)) != Some(original) {
                let killed = reap_everything();
                eprintln!(
                    "\nxtask: the process that started this run is gone; killed {killed} child \
                     process(es) and stopping rather than carrying on orphaned"
                );
                // 143 == 128 + SIGTERM. The parent was almost certainly
                // terminated, and this process is finishing for that reason,
                // so it reports the same thing the parent did.
                std::process::exit(143);
            }
        }
    });
}

/// Every transitive child of `root`, deepest last, read from `/proc`.
///
/// Parent links only: a process that called `setsid` has already been
/// reparented to init and cannot be found this way, which is what
/// [`orphans_under`] is for.
fn descendants_of(root: u32) -> Vec<i32> {
    let mut by_parent: std::collections::BTreeMap<i32, Vec<i32>> =
        std::collections::BTreeMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if let Some(ppid) = parent_of(pid) {
            by_parent.entry(ppid).or_default().push(pid);
        }
    }

    let mut found = Vec::new();
    let mut frontier = vec![i32::try_from(root).unwrap_or(0)];
    while let Some(pid) = frontier.pop() {
        for child in by_parent.get(&pid).into_iter().flatten() {
            found.push(*child);
            frontier.push(*child);
        }
    }
    found
}

/// The parent pid recorded in `/proc/<pid>/stat`.
///
/// The comm field is parenthesised and may itself contain spaces and
/// parentheses, so the fields are counted from the LAST `)` rather than by
/// splitting the whole line.
fn parent_of(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = &stat[stat.rfind(')')? + 1..];
    // After `)` the fields are: state, ppid, ...
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

/// A process still running against a directory nothing owns any more.
pub(crate) struct Orphan {
    pub(crate) pid: i32,
    /// How long it has been running. A leftover's age is the evidence that it
    /// belongs to a previous run rather than to this one.
    pub(crate) age: std::time::Duration,
    pub(crate) command: String,
}

impl std::fmt::Display for Orphan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let command = if self.command.len() > 120 {
            format!("{}...", &self.command[..120])
        } else {
            self.command.clone()
        };
        write!(
            formatter,
            "pid {} ({}m{:02}s old): {command}",
            self.pid,
            self.age.as_secs() / 60,
            self.age.as_secs() % 60,
        )
    }
}

/// Every live process's pid and command line, from `/proc`.
///
/// Read once and filtered twice, because the second filter's needles come out
/// of the first filter's results.
fn command_lines() -> Vec<(i32, String)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        // NUL-separated argv. Read as bytes: an argument can be any byte
        // sequence, and a lossy conversion is fine for a substring test. An
        // empty read is a kernel thread, or a process that exited underneath
        // the directory listing.
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        lines.push((
            pid,
            String::from_utf8_lossy(&raw)
                .replace('\0', " ")
                .trim_end()
                .to_owned(),
        ));
    }
    lines
}

/// The private `epmd` port a corpus child was launched with, from its own
/// argv.
///
/// Taken from the leftover rather than guessed: the port is ephemeral, so the
/// only thing that makes `epmd -port 40717` identifiable as OURS is that one
/// of our own processes names 40717.
fn epmd_port_of(command: &str) -> Option<&str> {
    let mut words = command.split_whitespace();
    while let Some(word) = words.next() {
        if word == "-epmd_port" {
            return words.next();
        }
    }
    None
}

/// Processes whose command line names a path under `dir`, excluding this
/// process's own tree, plus the private `epmd` daemons they name.
///
/// Identifies leftovers by the directory they are working in rather than by
/// parentage, because that is the only handle left on a process that called
/// `setsid`. `dir` is a per-worktree target path, so a sweep here cannot reach
/// another worktree's run.
///
/// The `epmd` pass exists because a private daemon's argv is only `epmd -port
/// <ephemeral>` -- nothing in it says "corpus". A stale one keeps answering for
/// the node names of a run that is gone, and the next run to be handed that
/// port fails its handshake with a message about cookies rather than about
/// `epmd`, which the harness already calls out as expensive to diagnose.
pub(crate) fn orphans_under(dir: &Path) -> Vec<Orphan> {
    let needle = dir.to_string_lossy().into_owned();
    let mine: BTreeSet<i32> = descendants_of(std::process::id()).into_iter().collect();
    let self_pid = i32::try_from(std::process::id()).unwrap_or(0);
    let lines = command_lines();

    let mut found: Vec<Orphan> = Vec::new();
    let mut epmd_ports: BTreeSet<&str> = BTreeSet::new();
    for (pid, command) in &lines {
        if *pid == self_pid || mine.contains(pid) || !names_directory(command, &needle) {
            continue;
        }
        if let Some(port) = epmd_port_of(command) {
            epmd_ports.insert(port);
        }
        found.push(Orphan {
            pid: *pid,
            age: process_age(*pid),
            command: command.clone(),
        });
    }

    if !epmd_ports.is_empty() {
        for (pid, command) in &lines {
            if *pid == self_pid || mine.contains(pid) {
                continue;
            }
            let is_epmd = command
                .split_whitespace()
                .next()
                .is_some_and(|program| program.rsplit('/').next() == Some("epmd"));
            let names_our_port = command
                .split_whitespace()
                .skip_while(|word| *word != "-port")
                .nth(1)
                .is_some_and(|port| epmd_ports.contains(port));
            if is_epmd && names_our_port {
                found.push(Orphan {
                    pid: *pid,
                    age: process_age(*pid),
                    command: command.clone(),
                });
            }
        }
    }

    found.sort_by_key(|orphan| orphan.pid);
    found
}

/// Whether `command` names `directory` itself or something inside it.
///
/// A plain substring test would let one suite's sweep reach another whose
/// directory name merely starts with the same characters. The match has to end
/// at a path or argument boundary; nothing else in an argv can follow a
/// directory a process is actually working in.
fn names_directory(command: &str, directory: &str) -> bool {
    command.match_indices(directory).any(|(at, _)| {
        matches!(
            command[at + directory.len()..].chars().next(),
            None | Some('/' | ' ')
        )
    })
}

/// How long a process has been running, from the mtime of its `/proc` entry.
///
/// Linux stamps `/proc/<pid>` at process creation. A clock that cannot answer
/// yields zero rather than an error: the age is reported alongside the command
/// line, and a missing age does not change what is killed.
fn process_age(pid: i32) -> std::time::Duration {
    std::fs::metadata(format!("/proc/{pid}"))
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|started| std::time::SystemTime::now().duration_since(started).ok())
        .unwrap_or_default()
}

/// Report and kill everything [`orphans_under`] finds, loudly.
///
/// Loudly on purpose. A leftover emulator is invisible until someone reads a
/// process table, and its whole cost lands on whoever measures next. Returns
/// how many were killed.
pub(crate) fn reap_orphans_under(dir: &Path) -> usize {
    let orphans = orphans_under(dir);
    if orphans.is_empty() {
        return 0;
    }
    eprintln!(
        "xtask: {} process(es) from an earlier run are still running under {}; killing them \
         before starting:",
        orphans.len(),
        dir.display()
    );
    for orphan in &orphans {
        eprintln!("  {orphan}");
        kill_group(orphan.pid);
        kill_pid(orphan.pid);
    }
    orphans.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parser has to survive the comm field, which is the one field that
    /// can contain the separator AND the delimiter. A real `dreamvm` under
    /// `perf` has shown up as `(dreamvm (jit))`.
    #[test]
    fn a_process_name_containing_spaces_and_parens_still_yields_its_parent() {
        // Fields as Linux writes them: pid, (comm), state, ppid, ...
        let line = "4242 (weird (name) here) S 1234 4242 4242 0 -1 4194304";
        let after_comm = &line[line.rfind(')').expect("closing paren") + 1..];
        let ppid: i32 = after_comm
            .split_whitespace()
            .nth(1)
            .expect("ppid field")
            .parse()
            .expect("numeric ppid");
        assert_eq!(ppid, 1234);
    }

    /// A supervised child's group is registered while it lives and gone once
    /// it is reaped, because the signal handler kills by group id and a stale
    /// id can name a process that was never ours.
    #[test]
    #[cfg(unix)]
    fn a_supervised_child_deregisters_its_group_when_it_finishes() {
        let mut child =
            SupervisedChild::spawn(Command::new("true").stdout(std::process::Stdio::null()))
                .expect("spawn true");
        let pgid = i32::try_from(child.id()).expect("pid fits");
        assert!(
            live_groups().lock().expect("registry").contains(&pgid),
            "a live child's group should be registered"
        );
        child.finish().expect("reap");
        assert!(
            !live_groups().lock().expect("registry").contains(&pgid),
            "a reaped child's group should be deregistered"
        );
    }

    /// The point of the group: a child's OWN children die with it. `sh` here
    /// stands in for the escript that starts an emulator -- signalling only the
    /// direct child is exactly what used to leave the emulator running.
    #[test]
    #[cfg(unix)]
    fn killing_a_supervised_child_takes_its_grandchildren_with_it() {
        let marker = tempfile::tempdir().expect("temp dir");
        let touched = marker.path().join("grandchild-still-alive");
        // The grandchild outlives its parent by design: `sh` exits at once and
        // leaves a background sleeper which, after 3s, proves it survived.
        let script = format!("( sleep 3; : > {} ) & exit 0", touched.display());
        let mut child = SupervisedChild::spawn(
            Command::new("sh")
                .arg("-c")
                .arg(&script)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .expect("spawn sh");
        // `finish` kills the group first, so the sleeper goes with the shell.
        child.finish().expect("reap");
        std::thread::sleep(std::time::Duration::from_millis(3500));
        assert!(
            !touched.exists(),
            "the grandchild survived the group kill and wrote {}",
            touched.display()
        );
    }

    /// One suite's sweep must not reach a sibling whose directory name merely
    /// begins with the same characters. Under `regen-all` those siblings are
    /// running at the same time.
    #[test]
    fn a_directory_needle_stops_at_a_path_boundary() {
        assert!(names_directory(
            "erl -pa /t/corpus-run/a-SUITE",
            "/t/corpus-run/a-SUITE"
        ));
        assert!(names_directory(
            "escript /t/corpus-run/a-SUITE/run.escript",
            "/t/corpus-run/a-SUITE"
        ));
        assert!(!names_directory(
            "escript /t/corpus-run/a-SUITE-2/run.escript",
            "/t/corpus-run/a-SUITE"
        ));
    }

    /// The signature scan matches on the working path, so it finds a process
    /// that has been reparented away from us -- and skips one that has not.
    #[test]
    #[cfg(unix)]
    fn a_process_named_by_its_work_directory_is_found_and_reaped() {
        let work = tempfile::tempdir().expect("temp dir");
        let marker = work.path().join("held-open");
        std::fs::write(&marker, b"").expect("marker file");
        // A REAL orphan, not just a detached one: the intermediate shell exits
        // immediately, so the reader is reparented to init and no parent link
        // leads back here. That is the shape `run_erl` and `erl -detached`
        // leave behind, and the one the descendant walk cannot see. `tail -f`
        // stands in for the emulator because it blocks and keeps the work path
        // in its argv, which is the only handle that survives reparenting.
        let launcher = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "setsid tail -f {} >/dev/null 2>&1 & exit 0",
                marker.display()
            ))
            .status()
            .expect("launch a detached reader");
        assert!(launcher.success(), "the launcher shell failed: {launcher}");
        std::thread::sleep(std::time::Duration::from_millis(300));

        let found = orphans_under(work.path());
        assert_eq!(
            found.len(),
            1,
            "expected exactly the orphaned reader under {}, got {:?}",
            work.path().display(),
            found.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
        assert!(
            !descendants_of(std::process::id()).contains(&found[0].pid),
            "the reader should have been reparented away from this process, \
             so the parent walk alone could not have found it"
        );

        assert_eq!(reap_orphans_under(work.path()), 1);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            orphans_under(work.path()).is_empty(),
            "the reaper left something behind"
        );
    }
}
