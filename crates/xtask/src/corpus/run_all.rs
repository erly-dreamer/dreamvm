//! Fan-out drivers: regenerate or run every baselined suite in parallel child processes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::otp_matrix::OtpMatrix;
use crate::workspace::workspace_root;

use super::baseline::partial_record_summary;
use super::inventory::{discover_suites, named_corpus};
use super::{SuiteId, baselined_suites, corpus_run_dir};

/// `cargo xtask corpus-regen-all [--jobs N] [--only PATTERN] [--rerecord]` --
/// record a baseline for every corpus suite that has none, several at a time.
///
/// `--rerecord` widens the queue to suites that already have a baseline. The
/// default is deliberately the narrow one: a re-record rewrites verdicts that
/// review has already looked at, so it has to be asked for. It IS asked for
/// after a change that moves the ORACLE rather than DREAM -- a harness repair,
/// an OTP pin bump -- because `corpus run` compares only DREAM's side against
/// the recorded one and cannot see that the C BEAM column moved underneath it.
///
/// A single suite run leaves the host almost idle: measured at load ~1.5 on 24
/// cores, because it is one BEAM process per engine run back to back. Four
/// hundred suites sequentially is most of a day; run in parallel it is about an
/// hour, and the harvest is the long pole in this whole program.
///
/// Every per-suite resource is already isolated -- work directory, epmd port,
/// node name -- so the parallelism needs no new separation. What it does need
/// is a corpus materialised BEFORE the threads start, since a concurrent first
/// fetch would race on the shared cache directory.
///
/// ## Why not saturate
///
/// Timing is the constraint, not cores. `queue_SUITE:oops` and
/// `dict_SUITE:store` have already been observed passing on a quiet host and
/// exceeding their Common Test timetrap under load, and the two engines for one
/// suite run back to back rather than simultaneously -- so wildly varying load
/// makes them see different conditions and turns a real comparison into a
/// coin flip. The default leaves headroom rather than filling the machine.
pub(crate) fn cmd_corpus_regen_all(
    jobs: Option<usize>,
    only: Option<&str>,
    rerecord: bool,
) -> Result<(), String> {
    let root = workspace_root()?;
    let baselined: BTreeSet<SuiteId> = baselined_suites(&root)?.into_iter().collect();
    // A pattern that begins `<corpus>/` lists only that corpus, so a cold
    // cache for any other corpus is neither fetched nor able to fail the run.
    let scope = match only {
        Some(pattern) => named_corpus(&root, pattern)?,
        None => None,
    };
    let candidates = discover_suites(&root, false, scope)?;

    let selected: Vec<&SuiteId> = candidates
        .values()
        .flatten()
        .filter(|id| only.is_none_or(|pattern| id.qualified().contains(pattern)))
        .collect();
    if let Some(pattern) = only
        && selected.is_empty()
    {
        return Err(format!(
            "corpus regen-all: no candidate suite matches --only {pattern:?}"
        ));
    }
    let mut queue: Vec<SuiteId> = selected
        .into_iter()
        .filter(|id| rerecord || !baselined.contains(*id))
        .cloned()
        .collect();
    queue.sort();
    queue.dedup();
    if queue.is_empty() {
        eprintln!("corpus regen-all: every selected candidate suite already has a baseline");
        return Ok(());
    }
    drive_parallel(&root, "regen", queue, jobs)
}

/// `cargo xtask corpus-run-all [--jobs N] [--only PATTERN]` -- verify every
/// committed baseline, in parallel.
///
/// This is the recurring operation, not the harvest: re-running the whole
/// corpus after a change is how a regression is caught, and doing it one suite
/// at a time wastes 23 of 24 cores. Parallel is the default here for the same
/// reason it is in `regen-all`.
///
/// Unlike `regen-all`, a failure here IS an error: a baseline that no longer
/// reproduces is exactly what this tier exists to report. So is a selection
/// that leaves nothing to compare: an `--only` pattern that matches no
/// baseline, or one whose every match has only a partial record. A successful
/// exit would otherwise claim a verification that never ran.
pub(crate) fn cmd_corpus_run_all(jobs: Option<usize>, only: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    let mut queue: Vec<SuiteId> = baselined_suites(&root)?
        .into_iter()
        .filter(|id| only.is_none_or(|pattern| id.qualified().contains(pattern)))
        .collect();
    queue.sort();
    if let Some(pattern) = only
        && queue.is_empty()
    {
        return Err(format!(
            "corpus run-all: no committed baseline matches --only {pattern:?}"
        ));
    }
    // Partial records are named here rather than run and quietly counted "ok".
    // A verification sweep that reports 400 of 400 while a dozen of them were
    // never comparable in the first place is exactly the overstatement the
    // Unknown column exists to prevent, one level up.
    let mut partial: Vec<(SuiteId, String)> = Vec::new();
    for suite in &queue {
        if let Some(summary) = partial_record_summary(&root, suite)? {
            partial.push((suite.clone(), summary));
        }
    }
    if !partial.is_empty() {
        let skipped: BTreeSet<&SuiteId> = partial.iter().map(|(suite, _)| suite).collect();
        queue.retain(|suite| !skipped.contains(suite));
        eprintln!(
            "corpus run-all: {} suite(s) have only a partial record and are NOT verified:\n  {}",
            partial.len(),
            partial
                .iter()
                .map(|(suite, summary)| format!("{suite} ({summary})"))
                .collect::<Vec<_>>()
                .join("\n  ")
        );
    }
    if queue.is_empty() {
        if !partial.is_empty() {
            return Err(format!(
                "corpus run-all: verified nothing; every selected suite ({}) has only a \
                 partial record",
                partial.len()
            ));
        }
        eprintln!("corpus run-all: no committed baselines to verify");
        return Ok(());
    }
    drive_parallel(&root, "run", queue, jobs)
}

/// Fetch and compile every ecosystem package the queue names, once per engine
/// it will be asked for, before the fan-out.
///
/// A package suite runs `mix test` inside the package's own Mix project, and
/// each engine owns its own build root so that neither runs the other's
/// compiled artifacts. That makes the first suite to reach a root responsible
/// for compiling the whole project; with N workers it is N suites arriving at
/// one empty root together, all but one blocked on Mix's build lock for the
/// length of that compile. Doing it here is the same shape as materialising
/// the corpora above, and for the same reason.
///
/// `regen` records both columns, so it needs both roots. `run` re-runs only
/// DREAM's, so compiling C BEAM's would be work nobody consumes.
fn warm_package_builds(root: &Path, action: &str, queue: &[SuiteId]) -> Result<(), String> {
    let packages = crate::ecosystem::load(root)?;
    let named: BTreeSet<&str> = queue.iter().map(|suite| suite.corpus.as_str()).collect();
    let wanted: Vec<&crate::ecosystem::Package> = packages
        .iter()
        .filter(|package| package.tier == "baselined" && named.contains(package.name.as_str()))
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let engines: &[&str] = if action == "regen" {
        &["cbeam", "dream"]
    } else {
        &["dream"]
    };
    let elixir =
        dreamvm_test::toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;
    for package in wanted {
        let project = crate::ecosystem::package_project(root, package)?;
        crate::ecosystem::fetch_package_deps(package, &project, &elixir)?;
        for engine in engines {
            eprintln!(
                "corpus {action}-all: compiling {} under {engine} before the fan-out ...",
                package.name
            );
            crate::ecosystem::compile_package(root, package, &project, &elixir, engine)?;
        }
    }
    Ok(())
}

/// How one child `cargo xtask corpus <action> <suite>` ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ChildOutcome {
    /// The child exited zero.
    Passed,
    /// The child ran and exited unsuccessfully; `code` is `None` for a signal.
    Failed { code: Option<i32> },
    /// The child could not be started or supervised, so the suite was never
    /// compared at all.
    NotRun(String),
}

impl std::fmt::Display for ChildOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Passed => f.write_str("passed"),
            Self::Failed { code: Some(code) } => write!(f, "exit {code}"),
            Self::Failed { code: None } => f.write_str("killed by a signal"),
            Self::NotRun(error) => write!(f, "not run: {error}"),
        }
    }
}

/// Where one suite's child output goes: a file beside its work trees under
/// the corpus run directory, overwritten by the next attempt.
fn child_log_path(root: &Path, action: &str, suite: &SuiteId) -> PathBuf {
    corpus_run_dir(root).join(format!("{}-{action}-all.log", suite.slug()))
}

/// Record or verify one suite through a child `cargo xtask`, supervised, with
/// its stdout and stderr written to `log`.
///
/// Supervised because this thread blocks in `wait` for the length of a whole
/// suite, and an interrupt arriving in that window used to orphan the entire
/// subtree below it: `cargo`, the child `xtask`, its escript, and the BEAM
/// emulators the escript started. Its own process group means one signal
/// reaches all of them.
fn run_child_xtask(root: &Path, action: &str, suite: &SuiteId, log: &Path) -> ChildOutcome {
    // The QUALIFIED name, so the child resolves the same suite this thread
    // picked rather than re-searching by a basename that may name several.
    let mut command = Command::new("cargo");
    command
        .args(["xtask", "corpus", action, &suite.qualified()])
        .current_dir(root);
    run_logged_child(command, log)
}

/// Run `command` supervised to its own exit, with stdin null and both output
/// streams written to `log`.
pub(super) fn run_logged_child(mut command: Command, log: &Path) -> ChildOutcome {
    let mut launch = || -> std::io::Result<std::process::ExitStatus> {
        if let Some(parent) = log.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stdout = std::fs::File::create(log)?;
        let stderr = stdout.try_clone()?;
        let mut child = crate::reaper::SupervisedChild::spawn(
            command
                .stdin(std::process::Stdio::null())
                .stdout(stdout)
                .stderr(stderr),
        )?;
        child.wait()
    };
    match launch() {
        Ok(status) if status.success() => ChildOutcome::Passed,
        Ok(status) => ChildOutcome::Failed {
            code: status.code(),
        },
        Err(error) => ChildOutcome::NotRun(error.to_string()),
    }
}

/// Drive `cargo xtask corpus <action> <suite>` across a queue, N at a time.
fn drive_parallel(
    root: &Path,
    action: &str,
    queue: Vec<SuiteId>,
    jobs: Option<usize>,
) -> Result<(), String> {
    // Before anything starts, and across every work tree rather than one:
    // this is the top of the fan-out, so a leftover here is from a PREVIOUS
    // harvest, and letting it run means measuring this one against a host it
    // is still loading. The per-suite sweep in `run_suite` cannot do this --
    // it only knows about the one directory it is about to delete.
    //
    // "Previous" is what makes it safe, and it is the same assumption the work
    // trees themselves already make: two corpus commands running at once in
    // one worktree would share and delete each other's directories regardless.
    let leftover = crate::reaper::reap_orphans_under(&corpus_run_dir(root));
    if leftover > 0 {
        eprintln!(
            "corpus {action}-all: reaped {leftover} process(es) left by an earlier run before \
             starting"
        );
    }

    // Materialise every corpus the queue names once, before any thread
    // starts. A suite run materialises only its own corpus, so the others are
    // nobody's dependency here.
    let named: BTreeSet<&str> = queue.iter().map(|suite| suite.corpus.as_str()).collect();
    let matrix = OtpMatrix::load(root)?;
    for corpus in matrix
        .corpora
        .iter()
        .filter(|corpus| named.contains(corpus.name.as_str()))
    {
        let _ = crate::upstream_corpus::materialize(root, corpus)?;
    }
    warm_package_builds(root, action, &queue)?;

    let jobs = jobs
        .unwrap_or_else(default_jobs)
        .clamp(1, queue.len().max(1));
    eprintln!(
        "corpus {action}-all: {} suite(s), {jobs} at a time",
        queue.len()
    );

    let total = queue.len();
    let pending = std::sync::Mutex::new(queue);
    let failures = std::sync::Mutex::new(Vec::<(SuiteId, ChildOutcome)>::new());
    let done = std::sync::atomic::AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let Some(suite) = pending.lock().expect("queue lock").pop() else {
                        return;
                    };
                    // Each suite is recorded through a child `xtask`, so a
                    // panic or an abort in one cannot take the harvest down.
                    let log = child_log_path(root, action, &suite);
                    let outcome = run_child_xtask(root, action, &suite, &log);
                    let index = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    if let ChildOutcome::Passed = outcome {
                        eprintln!("  [{index}/{total}] {suite}");
                    } else {
                        eprintln!(
                            "  [{index}/{total}] {suite} FAILED ({outcome}); log: {}",
                            log.display()
                        );
                        failures
                            .lock()
                            .expect("failure lock")
                            .push((suite, outcome));
                    }
                }
            });
        }
    });

    let failures = failures.into_inner().expect("failure lock");

    // Re-run failed suites one at a time before reporting them.
    //
    // Measured: verifying 30 suites 8-way produced 3 divergences, and all of
    // them passed when re-run alone. Timetrap-marginal suites -- `small_SUITE`
    // compiling a module per case, `bif_SUITE` -- are decided by host load, and
    // a baseline recorded on a quiet host does not reproduce under a full one.
    //
    // Lowering the job count would trade a lot of speed for that, and would
    // still be a guess. A serial retry is the cheaper signal: a suite that
    // passes on retry is counted ok, and one that fails both times is reported.
    // The pair of outcomes does not say why the first attempt failed, so both
    // are printed with their logs and no cause is named. A suite whose child
    // never ran is not retried; a retry tells nothing about a launch failure.
    let mut not_run = Vec::new();
    let mut failed = Vec::new();
    for (suite, outcome) in failures {
        match outcome {
            ChildOutcome::NotRun(_) => not_run.push((suite, outcome)),
            _ => failed.push((suite, outcome)),
        }
    }
    if !failed.is_empty() {
        eprintln!(
            "corpus {action}-all: re-running {} failed suite(s) serially",
            failed.len()
        );
        let mut confirmed = Vec::new();
        for (suite, first) in failed {
            let first_log = child_log_path(root, action, &suite);
            let retry_log = first_log.with_extension("retry.log");
            match run_child_xtask(root, action, &suite, &retry_log) {
                ChildOutcome::Passed => eprintln!(
                    "  {suite}: first attempt {first} (log: {}); serial retry passed; counted ok",
                    first_log.display()
                ),
                // The first attempt's failure stands; the retry adds only
                // that it could not be launched.
                ChildOutcome::NotRun(error) => {
                    eprintln!(
                        "  {suite}: first attempt {first} (log: {}); serial retry not run: \
                         {error}",
                        first_log.display()
                    );
                    confirmed.push((suite, first));
                }
                retried => {
                    eprintln!(
                        "  {suite}: first attempt {first} (log: {}); serial retry {retried} \
                         (log: {})",
                        first_log.display(),
                        retry_log.display()
                    );
                    confirmed.push((suite, retried));
                }
            }
        }
        failed = confirmed;
    }

    let bad = failed.len() + not_run.len();
    eprintln!("corpus {action}-all: {} ok, {bad} not", total - bad);
    if bad == 0 {
        return Ok(());
    }
    let list = |suites: &[(SuiteId, ChildOutcome)]| {
        suites
            .iter()
            .map(|(suite, outcome)| format!("{suite} ({outcome})"))
            .collect::<Vec<_>>()
            .join("\n  ")
    };
    let mut report = Vec::new();
    if !failed.is_empty() {
        let what = if action == "run" {
            "failed verification"
        } else {
            "could not be recorded"
        };
        report.push(format!(
            "{} suite(s) {what}:\n  {}",
            failed.len(),
            list(&failed)
        ));
    }
    if !not_run.is_empty() {
        report.push(format!(
            "{} suite(s) were never run:\n  {}",
            not_run.len(),
            list(&not_run)
        ));
    }
    let report = report.join("\n");
    if action == "run" {
        // A baseline that no longer reproduces is the whole point of the tier.
        // The child logs say whether a suite diverged or aborted first.
        return Err(report);
    }
    // Recording is different: a suite DREAM cannot run is a finding that needs
    // a human to classify, so naming them is the useful output rather than an
    // error that stops the rest of the harvest being usable.
    eprintln!("{report}");
    Ok(())
}

/// Half the machine, leaving headroom so timetrap-marginal suites are not
/// decided by load. Never fewer than one, never more than eight -- past that
/// the shared Cargo target lock and the corpus cache serialise anyway.
fn default_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(1, 8))
        .unwrap_or(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fan-out's child runner lets a child run to its own exit and keeps
    /// what it printed, rather than cancelling it at launch.
    #[test]
    #[cfg(unix)]
    fn a_logged_child_reports_its_own_exit_code_and_output() {
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("logs/suite.log");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "sleep 0.2; echo to-stdout; echo to-stderr >&2; exit 7",
        ]);

        let outcome = run_logged_child(command, &log);

        assert_eq!(outcome, ChildOutcome::Failed { code: Some(7) });
        let logged = std::fs::read_to_string(&log).expect("read log");
        assert!(
            logged.contains("to-stdout") && logged.contains("to-stderr"),
            "{logged:?}"
        );
    }
}
