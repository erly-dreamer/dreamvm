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
//! 4. [`orphans_under_any`] finds leftovers by their WORK DIRECTORY -- from
//!    `/proc/<pid>/cwd` as well as from the argv -- rather than by parentage,
//!    which is the only thing that still identifies a process that called
//!    `setsid` (`run_erl`, `erl -detached`) and was reparented away. It takes
//!    several roots, and [`work_roots_named`] discovers them the same way,
//!    because the host is shared: an agent-pool slot's leftovers are charged to
//!    every other slot on the box and no slot can read another's target
//!    directory.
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

/// Whether `pid`'s group is still registered for the interrupt handler.
#[cfg(test)]
pub(crate) fn group_is_registered(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|pgid| live_groups().lock().expect("registry").contains(&pgid))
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
    /// Whether the group has been killed and deregistered.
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

    /// Whether the child has exited, WITHOUT reaping it.
    ///
    /// `Child::try_wait` reaps an exited leader, which frees its pid while the
    /// registry still holds the group id and [`finish`](Self::finish) is about
    /// to signal it: a recycled pid would then name an unrelated group.
    /// `waitid(WNOWAIT)` observes the exit and leaves the zombie, so the pid
    /// and the group id stay ours until `finish` has signalled and deregistered
    /// the group.
    pub(crate) fn exited(&mut self) -> std::io::Result<bool> {
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(self.pgid) {
            use rustix::process::{WaitId, WaitIdOptions, waitid};
            loop {
                match waitid(
                    WaitId::Pid(pid),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
                ) {
                    Ok(status) => return Ok(status.is_some()),
                    Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(self.child.try_wait()?.is_some())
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

    /// Block until the child exits on its own, then [`finish`](Self::finish)
    /// it: kill whatever it left in its group and return its own exit status.
    ///
    /// The child is observed with `waitid(WNOWAIT)`, which leaves it a zombie,
    /// so its pid, and with it the group id, is still ours when the group kill
    /// runs.
    pub(crate) fn wait(&mut self) -> std::io::Result<ExitStatus> {
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(self.pgid) {
            use rustix::process::{WaitId, WaitIdOptions, waitid};
            loop {
                match waitid(
                    WaitId::Pid(pid),
                    WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
                ) {
                    Ok(_) => break,
                    Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        self.finish()
    }

    /// Kill anything left in the group, then reap the child.
    ///
    /// The kill comes FIRST even when the child has already exited. A group
    /// member outliving its leader is a leak by definition. Called while the
    /// leader is still a zombie (as [`wait`](Self::wait) does), its pid, and
    /// with it the group id, cannot have been reused by an unrelated process.
    /// [`exited`](Self::exited) observes the exit without reaping for the same
    /// reason.
    ///
    /// On a child that is still running this is cancellation: the group is
    /// killed before the child had a chance to finish.
    ///
    /// The group is deregistered BEFORE the leader is reaped. The interrupt
    /// handler signals registered groups while holding the registry lock, so
    /// once `release` returns it can no longer name this group, and until it
    /// returns the unreaped leader keeps the pid, and with it the group id,
    /// from being recycled for an unrelated process.
    ///
    /// A repeated call only collects the already-reaped status: once the group
    /// is released its id may belong to an unrelated process, so it is never
    /// signalled again.
    pub(crate) fn finish(&mut self) -> std::io::Result<ExitStatus> {
        if !self.finished {
            kill_group(self.pgid);
            self.release();
        }
        self.child.wait()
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
            self.release();
            let _ = self.child.wait();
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

/// `SIGKILL` one process, ignoring a pid that is already gone. Returns whether
/// the signal was delivered.
fn kill_pid(pid: i32) -> bool {
    #[cfg(unix)]
    {
        rustix::process::Pid::from_raw(pid).is_some_and(|pid| {
            rustix::process::kill_process(pid, rustix::process::Signal::KILL).is_ok()
        })
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// `SIGKILL` the process that was `(pid, start_ticks)` when it was observed.
///
/// A bare pid from an earlier `/proc` snapshot may name a different process by
/// the time it is signalled. On Linux a pidfd is opened first and the start
/// time re-read afterwards: a pid recycled before the open yields a different
/// start time and is skipped, and one recycled after it is irrelevant because
/// the pidfd stays bound to the original process.
///
/// Returns whether the signal was delivered. A process that is already gone
/// (`ESRCH`) or whose pid was recycled is skipped quietly; any other failure
/// leaves a process running, so it is reported and counts as not signalled.
fn kill_identified(pid: i32, start_ticks: u64) -> bool {
    #[cfg(target_os = "linux")]
    {
        use rustix::io::Errno;
        use rustix::process::{PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
        let Some(raw) = rustix::process::Pid::from_raw(pid) else {
            return false;
        };
        let pidfd = match pidfd_open(raw, PidfdFlags::empty()) {
            Ok(pidfd) => pidfd,
            Err(Errno::SRCH) => return false,
            Err(error) => {
                eprintln!("xtask: could not open a pidfd for pid {pid} ({error}); it may survive");
                return false;
            }
        };
        if proc_stat(pid).is_none_or(|stat| stat.start_ticks != start_ticks) {
            return false;
        }
        match pidfd_send_signal(&pidfd, Signal::KILL) {
            Ok(()) => true,
            Err(Errno::SRCH) => false,
            Err(error) => {
                eprintln!("xtask: could not signal pid {pid} ({error}); it may survive");
                false
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = start_ticks;
        kill_pid(pid)
    }
}

/// Reap every supervised group and every `/proc` descendant of this process.
///
/// Returns how many processes were actually signalled, which is what the interrupt
/// notice reports: a number is the difference between "it stopped" and "it
/// stopped and took its emulators with it".
pub(crate) fn reap_everything() -> usize {
    // Collected BEFORE anything is killed, while the parent links still
    // describe the tree. Killing first would reparent the survivors to init
    // and make the rest of the walk find nothing.
    let descendants = descendant_identities(std::process::id());

    // Signalled while the registry lock is held. `SupervisedChild::finish`
    // deregisters before it reaps the leader, so a group named here is one
    // whose leader pid has not been released yet; a snapshot acted on after
    // the lock was dropped could name a group that was reaped, retired and
    // recycled in the meantime.
    let mut signalled: BTreeSet<i32> = {
        let groups = live_groups().lock().expect("group registry");
        for pgid in groups.iter() {
            kill_group(*pgid);
        }
        groups.clone()
    };
    for (pid, start_ticks) in descendants {
        if !signalled.contains(&pid) && kill_identified(pid, start_ticks) {
            signalled.insert(pid);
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
/// [`orphans_under_any`] is for.
fn descendants_of(root: u32) -> Vec<i32> {
    descendant_identities(root)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect()
}

/// As [`descendants_of`], each paired with the start time read in the same
/// `/proc` access as its parent link, so a later signal can verify it still
/// names the process the tree walk saw ([`kill_identified`]).
///
/// A child that started before its parent cannot be that parent's child: the
/// parent pid was recycled after the child was reparented away from the
/// original, so the link is rejected along with everything beneath it.
fn descendant_identities(root: u32) -> Vec<(i32, u64)> {
    let root = i32::try_from(root).unwrap_or(0);
    let Some(root_stat) = proc_stat(root) else {
        return Vec::new();
    };
    let mut by_parent: std::collections::BTreeMap<i32, Vec<(i32, u64)>> =
        std::collections::BTreeMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if let Some(stat) = proc_stat(pid) {
            by_parent
                .entry(stat.ppid)
                .or_default()
                .push((pid, stat.start_ticks));
        }
    }

    let mut found = Vec::new();
    let mut frontier = vec![(root, root_stat.start_ticks)];
    while let Some((pid, parent_start)) = frontier.pop() {
        for &(child, start_ticks) in by_parent.get(&pid).into_iter().flatten() {
            if start_ticks >= parent_start {
                found.push((child, start_ticks));
                frontier.push((child, start_ticks));
            }
        }
    }
    found
}

/// This process, every process it started, and every process that started it.
///
/// Ancestors matter as much as descendants, and finding that out cost a real
/// scare: a sweep is normally invoked from a shell whose own command line
/// names the directory being swept, so the shell matches the signature, and
/// killing it kills the sweep. An ancestor cannot be a leftover in any case --
/// it is running this sweep.
fn own_process_tree() -> BTreeSet<i32> {
    let self_pid = i32::try_from(std::process::id()).unwrap_or(0);
    let mut tree: BTreeSet<i32> = descendants_of(std::process::id()).into_iter().collect();
    tree.insert(self_pid);
    let mut walker = Some(self_pid);
    while let Some(pid) = walker {
        walker = parent_of(pid).filter(|parent| *parent > 0 && tree.insert(*parent));
    }
    tree
}

/// The fields of `/proc/<pid>/stat` this module reads.
struct ProcStat {
    ppid: i32,
    /// Field 22, in `USER_HZ` ticks since boot.
    start_ticks: u64,
}

/// Parse `/proc/<pid>/stat`.
///
/// The comm field is parenthesised and may itself contain spaces and
/// parentheses, so the fields are counted from the LAST `)` rather than by
/// splitting the whole line. After it: state, ppid, pgrp, session, tty_nr,
/// tpgid, flags, minflt, cminflt, majflt, cmajflt, utime, stime, cutime,
/// cstime, priority, nice, num_threads, itrealvalue, starttime.
fn proc_stat(pid: i32) -> Option<ProcStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = &stat[stat.rfind(')')? + 1..];
    let mut fields = after_comm.split_whitespace();
    let ppid = fields.nth(1)?.parse().ok()?;
    let start_ticks = fields.nth(17)?.parse().ok()?;
    Some(ProcStat { ppid, start_ticks })
}

/// The parent pid recorded in `/proc/<pid>/stat`.
fn parent_of(pid: i32) -> Option<i32> {
    proc_stat(pid).map(|stat| stat.ppid)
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

/// Every live process's pid, command line, and working directory, from
/// `/proc`.
///
/// Read once and filtered twice, because the second filter's needles come out
/// of the first filter's results.
///
/// The working directory is read as well as the argv because it is the
/// stronger handle and, for a whole class of leftover, the ONLY one. Five
/// emulators found alive on the host between four and eight hours after their
/// runs ended -- `erl -noinput -sname a1@b -eval net_adm:ping(...)`,
/// `erl -noshell -heart -sname heart_SUITE-reboot-50-...`, a bare
/// `erl -eval code:get_mode()` probe -- named no path at all in their argv,
/// while every one of them was still SITTING in its run's work directory. A
/// process cannot shed its cwd the way it sheds a parent link, so this reaches
/// the peers a suite starts, which are exactly the ones that outlive it.
fn process_signatures() -> Vec<ProcessSignature> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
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
        found.push(ProcessSignature {
            pid,
            command: String::from_utf8_lossy(&raw)
                .replace('\0', " ")
                .trim_end()
                .to_owned(),
            // Unreadable for another user's process, and gone for one that
            // exited mid-scan. Either way the argv is still a signature.
            cwd: std::fs::read_link(format!("/proc/{pid}/cwd")).ok(),
        });
    }
    found
}

/// What a live process publishes about where it is working.
struct ProcessSignature {
    pid: i32,
    command: String,
    /// Its working directory, when `/proc` will say.
    cwd: Option<std::path::PathBuf>,
}

/// The programs a corpus run starts, for which SITTING in a work directory is
/// evidence of belonging to it.
///
/// The argv signature needs no such list: a process that names a path is
/// working on it whatever it is. A working directory is weaker evidence --
/// anyone can `cd` anywhere, and the first host-wide sweep with cwd matching
/// turned up a `tmux` session and two interactive shells parked in a dead run's
/// log directory alongside the five emulators. Killing a person's shell to
/// reclaim a core is not a trade this makes, so the cwd signature is trusted
/// only for the emulator and the programs it spawns.
const BEAM_PROGRAMS: &[&str] = &[
    "beam",
    "beam.smp",
    // The DREAM side of a corpus run. Its own invocation names the work
    // directory, but the peers a suite starts under it inherit `progname` and
    // come out as bare `dreamvm -sname ...`, which is the same shape as the
    // `erl` peers below and needs the same handle.
    "dreamvm",
    "epmd",
    "erl",
    "erl_call",
    "erl_child_setup",
    "erlexec",
    "escript",
    "heart",
    "inet_gethost",
    "run_erl",
    "to_erl",
];

impl ProcessSignature {
    /// Whether this process is working under `directory`.
    fn works_under(&self, directory: &str) -> bool {
        names_directory(&self.command, directory) || self.sits_in(directory)
    }

    /// Whether this process's working directory is under `directory` AND it is
    /// a program a run starts. See [`BEAM_PROGRAMS`].
    fn sits_in(&self, directory: &str) -> bool {
        self.is_beam_program()
            && self
                .cwd
                .as_ref()
                .is_some_and(|cwd| names_directory(&cwd.to_string_lossy(), directory))
    }

    /// Whether `argv[0]` is one of [`BEAM_PROGRAMS`].
    fn is_beam_program(&self) -> bool {
        self.command
            .split_whitespace()
            .next()
            .and_then(|program| program.rsplit('/').next())
            .is_some_and(|program| BEAM_PROGRAMS.contains(&program))
    }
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

/// The same, across several work-directory roots at once.
///
/// Identifies leftovers by the directory they are working in rather than by
/// parentage, because that is the only handle left on a process that called
/// `setsid`. Each root is a target path, and a target path belongs to one
/// worktree -- so a sweep of one root cannot reach another worktree's run, and
/// reaching those is exactly why a caller passes several.
///
/// The `epmd` pass exists because a private daemon's argv is only `epmd -port
/// <ephemeral>` -- nothing in it says "corpus". A stale one keeps answering for
/// the node names of a run that is gone, and the next run to be handed that
/// port fails its handshake with a message about cookies rather than about
/// `epmd`, which the harness already calls out as expensive to diagnose.
pub(crate) fn orphans_under_any(dirs: &[std::path::PathBuf]) -> Vec<Orphan> {
    let needles: Vec<String> = dirs
        .iter()
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect();
    let mine = own_process_tree();
    let lines = process_signatures();

    let mut found: Vec<Orphan> = Vec::new();
    let mut epmd_ports: BTreeSet<&str> = BTreeSet::new();
    for process in &lines {
        if mine.contains(&process.pid) || !needles.iter().any(|needle| process.works_under(needle))
        {
            continue;
        }
        if let Some(port) = epmd_port_of(&process.command) {
            epmd_ports.insert(port);
        }
        found.push(Orphan {
            pid: process.pid,
            age: process_age(process.pid),
            command: process.command.clone(),
        });
    }

    if !epmd_ports.is_empty() {
        for process in &lines {
            if mine.contains(&process.pid) {
                continue;
            }
            let is_epmd = process
                .command
                .split_whitespace()
                .next()
                .is_some_and(|program| program.rsplit('/').next() == Some("epmd"));
            let names_our_port = process
                .command
                .split_whitespace()
                .skip_while(|word| *word != "-port")
                .nth(1)
                .is_some_and(|port| epmd_ports.contains(port));
            if is_epmd && names_our_port {
                found.push(Orphan {
                    pid: process.pid,
                    age: process_age(process.pid),
                    command: process.command.clone(),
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

/// How long a process has been running: `starttime` from `/proc/<pid>/stat`
/// against `/proc/uptime`.
///
/// NOT the mtime of `/proc/<pid>`, which this used to read on the belief that
/// Linux stamps it at process creation. It does not. Ten leftovers found on one
/// host, started between four and eight hours apart, all reported the same
/// 56m40s, because the directory inode carries an unrelated timestamp that is
/// identical across every entry. The age is the evidence that a process belongs
/// to a previous run, so an age that is wrong -- and wrong in the direction of
/// looking recent -- is worse than no age at all.
///
/// `starttime` is in USER_HZ ticks, which the `/proc` ABI fixes at 100 on Linux
/// regardless of the kernel's own tick rate. A clock that cannot answer yields
/// zero rather than an error: the age is reported alongside the command line
/// and does not change what is killed.
fn process_age(pid: i32) -> std::time::Duration {
    const USER_HZ: f64 = 100.0;
    let uptime: f64 = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| text.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0);
    let started: f64 = process_start_ticks(pid).unwrap_or(0.0);
    std::time::Duration::from_secs_f64((uptime - started / USER_HZ).max(0.0))
}

/// Start time of `pid` in `USER_HZ` ticks.
fn process_start_ticks(pid: i32) -> Option<f64> {
    proc_stat(pid).map(|stat| stat.start_ticks as f64)
}

/// Report and kill everything [`orphans_under_any`] finds, loudly.
///
/// Loudly on purpose. A leftover emulator is invisible until someone reads a
/// process table, and its whole cost lands on whoever measures next. Returns
/// how many were killed.
pub(crate) fn reap_orphans_under(dir: &Path) -> usize {
    reap_orphans_under_any(&[dir.to_path_buf()])
}

/// The same, across several work-directory roots at once.
pub(crate) fn reap_orphans_under_any(dirs: &[std::path::PathBuf]) -> usize {
    let orphans = orphans_under_any(dirs);
    if orphans.is_empty() {
        return 0;
    }
    let where_ = dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    eprintln!(
        "xtask: {} process(es) from an earlier run are still running under {where_}; killing \
         them before starting:",
        orphans.len(),
    );
    for orphan in &orphans {
        eprintln!("  {orphan}");
        kill_group(orphan.pid);
        kill_pid(orphan.pid);
    }
    orphans.len()
}

/// Every distinct directory that a live process names and whose last component
/// is `component`.
///
/// The host-wide answer to "where is work of this kind running", for a caller
/// that cannot enumerate the roots itself. A pool slot's target directory is
/// private to that slot -- this process cannot read another slot's Cargo
/// configuration, and hard-coding the pool's naming convention would go stale
/// the first time somebody ran outside it. What every such run DOES publish is
/// the directory in its own argv, which is already how a leftover is
/// identified, so the roots come from the same place the leftovers do.
///
/// A root appears here only while something is running under it, which is the
/// only case a sweep cares about.
pub(crate) fn work_roots_named(component: &str) -> Vec<std::path::PathBuf> {
    let marker = format!("/{component}");
    let mine = own_process_tree();
    let mut roots: BTreeSet<String> = BTreeSet::new();
    for process in process_signatures() {
        if mine.contains(&process.pid) {
            continue;
        }
        // Same asymmetry as `ProcessSignature::works_under`: a cwd is a root
        // only for a program a run starts.
        let cwd = process
            .is_beam_program()
            .then(|| {
                process
                    .cwd
                    .as_ref()
                    .map(|cwd| cwd.to_string_lossy().into_owned())
            })
            .flatten();
        for text in [Some(process.command), cwd].into_iter().flatten() {
            for (at, _) in text.match_indices(&marker) {
                let end = at + marker.len();
                // The same boundary rule `names_directory` uses: `corpus-run`
                // must be a whole path component, not the head of
                // `corpus-run-old`.
                if !matches!(text[end..].chars().next(), None | Some('/' | ' ')) {
                    continue;
                }
                let word_start = text[..at].rfind(' ').map_or(0, |space| space + 1);
                let word = &text[word_start..end];
                // `--work=/path/corpus-run` is one argv word carrying a path;
                // the path starts at its first `/`.
                if let Some(slash) = word.find('/') {
                    roots.insert(word[slash..].to_owned());
                }
            }
        }
    }
    roots.into_iter().map(std::path::PathBuf::from).collect()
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

    /// The interrupt handler signals registered groups under the registry lock,
    /// so a group id must stay reserved by its unreaped leader until the group
    /// has been deregistered. Holding the lock parks `finish` between its kill
    /// and its release: the killed leader must still be a zombie then.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_group_is_deregistered_before_its_leader_is_reaped() {
        use std::time::{Duration, Instant};

        fn is_zombie(pid: u32) -> bool {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let after_comm = &stat[stat.rfind(')')? + 1..];
                    Some(after_comm.trim_start().starts_with('Z'))
                })
                .unwrap_or(false)
        }

        let mut child = SupervisedChild::spawn(
            Command::new("sleep")
                .arg("30")
                .stdout(std::process::Stdio::null()),
        )
        .expect("spawn sleep");
        let pid = child.id();
        let registry = live_groups().lock().expect("registry");
        let finisher = std::thread::spawn(move || child.finish().expect("finish"));

        let deadline = Instant::now() + Duration::from_secs(10);
        while !is_zombie(pid) {
            assert!(
                Instant::now() < deadline,
                "the killed leader was reaped (or never killed) while the registry lock was held"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            is_zombie(pid),
            "the leader was reaped before its group was deregistered"
        );
        drop(registry);
        finisher.join().expect("finisher thread");
        assert!(
            !live_groups()
                .lock()
                .expect("registry")
                .contains(&(pid as i32))
        );
    }

    /// A recorded identity whose start time no longer matches names a recycled
    /// pid: it must not be signalled. The matching identity is.
    #[test]
    #[cfg(target_os = "linux")]
    fn an_identified_kill_skips_a_pid_whose_start_time_differs() {
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = i32::try_from(child.id()).expect("pid fits");
        let start = proc_stat(pid).expect("stat").start_ticks;

        assert!(!kill_identified(pid, start + 1));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            child.try_wait().expect("poll").is_none(),
            "a mismatched identity must not be killed"
        );

        assert!(kill_identified(pid, start));
        let status = child.wait().expect("reap");
        assert!(
            !status.success(),
            "matching identity should be killed: {status:?}"
        );
    }

    /// A second `finish` after the group was released only collects the status:
    /// the group id may by then belong to an unrelated process.
    #[test]
    #[cfg(unix)]
    fn finishing_twice_never_signals_a_released_group() {
        use std::os::unix::process::CommandExt;
        let mut child =
            SupervisedChild::spawn(Command::new("true").stdout(std::process::Stdio::null()))
                .expect("spawn true");
        child.finish().expect("first finish");

        // Stand in for a recycled group id with a live group of our own.
        let mut bystander = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn sleep");
        child.pgid = i32::try_from(bystander.id()).expect("pid fits");
        child.finish().expect("second finish");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let alive = bystander.try_wait().expect("poll").is_none();
        let _ = bystander.kill();
        let _ = bystander.wait();
        assert!(alive, "a repeated finish signalled a released group");
    }

    /// `wait` lets the child run to its own exit and returns that exit, rather
    /// than cancelling a child that is still working.
    #[test]
    #[cfg(unix)]
    fn waiting_on_a_supervised_child_returns_its_own_exit_code() {
        let mut child = SupervisedChild::spawn(
            Command::new("sh")
                .args(["-c", "sleep 0.2; exit 3"])
                .stdout(std::process::Stdio::null()),
        )
        .expect("spawn sh");
        let pgid = i32::try_from(child.id()).expect("pid fits");
        let status = child.wait().expect("wait");
        assert_eq!(status.code(), Some(3), "got {status:?}");
        assert!(
            !live_groups().lock().expect("registry").contains(&pgid),
            "a waited child's group should be deregistered"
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

    /// The class of leftover that names NOTHING in its argv. A suite's peer
    /// emulators -- `erl -noinput -sname a1@b -eval net_adm:ping(...)`,
    /// `erl -noshell -heart -sname heart_SUITE-reboot-50-...` -- carry no path
    /// at all, and five of them were found alive on one host between four and
    /// eight hours after their runs ended. Every one was still sitting in its
    /// run's work directory.
    #[test]
    #[cfg(unix)]
    fn a_leftover_that_names_no_path_is_found_by_its_working_directory() {
        let work = tempfile::tempdir().expect("temp dir");
        // `sleep` stands in for the emulator and, unlike `tail -f <path>`,
        // names nothing: the cwd is the only handle on it. The directory is
        // handed over as the launcher's own working directory rather than
        // written into its argv, or the launcher would be found by the argv
        // signature and prove nothing.
        let launcher = Command::new("sh")
            .current_dir(work.path())
            .arg("-c")
            .arg("setsid sh -c 'exec -a erl sleep 30' >/dev/null 2>&1 & exit 0")
            .status()
            .expect("launch a detached sleeper");
        assert!(launcher.success(), "the launcher shell failed: {launcher}");
        std::thread::sleep(std::time::Duration::from_millis(300));

        let roots = [work.path().to_path_buf()];
        let found = orphans_under_any(&roots);
        assert_eq!(
            found.len(),
            1,
            "expected the sleeper sitting in {}, got {:?}",
            work.path().display(),
            found.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
        assert_eq!(reap_orphans_under_any(&roots), 1);
    }

    /// A working directory is weaker evidence than a named path: anyone can
    /// `cd` anywhere. The first host-wide sweep with cwd matching turned up a
    /// `tmux` session and two interactive shells parked in a dead run's log
    /// directory, and killing a person's shell to reclaim a core is not a trade
    /// this makes.
    #[test]
    #[cfg(unix)]
    fn sitting_in_a_work_directory_only_counts_for_a_program_a_run_starts() {
        let emulator = ProcessSignature {
            pid: 1,
            command: "/tmp/dreamvm-runtime-x/bin/erl -noshell -heart -sname heart_SUITE-reboot"
                .to_owned(),
            cwd: Some(std::path::PathBuf::from("/t/corpus-run/heart-SUITE/logs")),
        };
        let shell = ProcessSignature {
            pid: 2,
            command: "-bash".to_owned(),
            cwd: Some(std::path::PathBuf::from("/t/corpus-run/heart-SUITE/logs")),
        };
        assert!(emulator.works_under("/t/corpus-run/heart-SUITE"));
        assert!(!shell.works_under("/t/corpus-run/heart-SUITE"));
    }

    /// The age is the evidence that a process belongs to a previous run, and it
    /// used to come from the mtime of `/proc/<pid>`, which is not process
    /// creation time: ten leftovers started hours apart all reported the same
    /// 56m40s. Wrong, and wrong in the direction of looking recent.
    #[test]
    #[cfg(unix)]
    fn a_process_age_is_its_real_age() {
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn a sleeper");
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let age = process_age(i32::try_from(child.id()).expect("pid fits"));
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            age >= std::time::Duration::from_millis(700)
                && age <= std::time::Duration::from_secs(30),
            "a process started ~1.2s ago must not read as {age:?}"
        );
    }

    /// The sweep is normally launched from a shell whose own command line
    /// names the directory being swept -- `xtask corpus reap <dir>` is exactly
    /// that shape. Matching an ancestor means killing the launcher, and in the
    /// `--all-slots` form it would also mean DISCOVERING a root from this
    /// process's own argv and then sweeping it.
    #[test]
    #[cfg(unix)]
    fn the_sweep_never_matches_its_own_ancestors() {
        let tree = own_process_tree();
        let self_pid = i32::try_from(std::process::id()).unwrap_or(0);
        assert!(tree.contains(&self_pid), "the sweep must exclude itself");
        let mut seen = BTreeSet::new();
        let mut walker = parent_of(self_pid);
        while let Some(pid) = walker.filter(|pid| *pid > 0 && seen.insert(*pid)) {
            assert!(
                tree.contains(&pid),
                "ancestor pid {pid} is missing from the sweep's own tree, so a sweep launched \
                 from it would kill it"
            );
            walker = parent_of(pid);
        }
        assert!(
            !seen.is_empty(),
            "the walk must climb at least to the parent that launched this test"
        );
    }

    /// One host, several worktrees, and no worktree can read another's target
    /// directory -- so a sweep that takes one root can only ever clear its own
    /// slot's leftovers while the rest keep a core apiece.
    #[test]
    #[cfg(unix)]
    fn a_sweep_of_several_roots_finds_a_leftover_in_each() {
        let first = tempfile::tempdir().expect("temp dir");
        let second = tempfile::tempdir().expect("temp dir");
        for work in [first.path(), second.path()] {
            let marker = work.join("held-open");
            std::fs::write(&marker, b"").expect("marker file");
            let launcher = Command::new("sh")
                .arg("-c")
                .arg(format!(
                    "setsid tail -f {} >/dev/null 2>&1 & exit 0",
                    marker.display()
                ))
                .status()
                .expect("launch a detached reader");
            assert!(launcher.success(), "the launcher shell failed: {launcher}");
        }
        std::thread::sleep(std::time::Duration::from_millis(300));

        let roots = [first.path().to_path_buf(), second.path().to_path_buf()];
        assert_eq!(
            orphans_under_any(&roots[..1]).len(),
            1,
            "one root sees only its own"
        );
        assert_eq!(
            orphans_under_any(&roots).len(),
            2,
            "both roots see both, which is the whole point of the wider sweep"
        );
        assert_eq!(reap_orphans_under_any(&roots), 2);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            orphans_under_any(&roots).is_empty(),
            "the reaper left something behind"
        );
    }

    /// A slot cannot name a sibling's target directory, so `--all-slots`
    /// recognises a root by its last component and takes the rest of the path
    /// from the argv of whatever is running there.
    #[test]
    #[cfg(unix)]
    fn a_work_root_is_discovered_from_a_running_process_argv() {
        let base = tempfile::tempdir().expect("temp dir");
        let root = base.path().join("corpus-run");
        std::fs::create_dir_all(&root).expect("work root");
        let marker = root.join("held-open");
        std::fs::write(&marker, b"").expect("marker file");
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

        let discovered = work_roots_named("corpus-run");
        assert!(
            discovered.contains(&root),
            "expected {} among the discovered roots, got {discovered:?}",
            root.display()
        );
        assert_eq!(reap_orphans_under_any(&[root]), 1);
    }

    /// Discovery has to read the cwd too, and for the same reason the sweep
    /// does: the leftovers that matter name no path. The first version tested
    /// "is this a program a run starts" by asking whether its cwd was under
    /// `/`, which `names_directory` answers NO for every ordinary path, so
    /// `--all-slots` silently discovered nothing from a working directory and
    /// found only what the argv already named.
    #[test]
    #[cfg(unix)]
    fn a_work_root_is_discovered_from_a_working_directory_alone() {
        let base = tempfile::tempdir().expect("temp dir");
        let root = base.path().join("corpus-run");
        let inside = root.join("otp-lib-kernel-test-heart-SUITE-erl-dream");
        std::fs::create_dir_all(&inside).expect("work root");
        let launcher = Command::new("sh")
            .current_dir(&inside)
            .arg("-c")
            .arg("setsid sh -c 'exec -a erl sleep 30' >/dev/null 2>&1 & exit 0")
            .status()
            .expect("launch a detached sleeper");
        assert!(launcher.success(), "the launcher shell failed: {launcher}");
        std::thread::sleep(std::time::Duration::from_millis(300));

        let discovered = work_roots_named("corpus-run");
        assert!(
            discovered.contains(&root),
            "nothing named {} in an argv, so only the cwd could find it; got \
             {discovered:?}",
            root.display()
        );
        assert_eq!(reap_orphans_under_any(&[root]), 1);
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

        let found = orphans_under_any(&[work.path().to_path_buf()]);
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
            orphans_under_any(&[work.path().to_path_buf()]).is_empty(),
            "the reaper left something behind"
        );
    }
}
