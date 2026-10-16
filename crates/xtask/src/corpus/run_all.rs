//! Fan-out drivers: regenerate or run every baselined suite in parallel child processes.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::otp_matrix::OtpMatrix;
use crate::workspace::workspace_root;

// @generated-imports
use super::baseline::partial_record_summary;
use super::inventory::candidate_suites;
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
    let candidates = candidate_suites(&root)?;

    let mut queue: Vec<SuiteId> = candidates
        .values()
        .flatten()
        .filter(|id| rerecord || !baselined.contains(*id))
        .filter(|id| only.is_none_or(|pattern| id.qualified().contains(pattern)))
        .cloned()
        .collect();
    queue.sort();
    queue.dedup();
    if queue.is_empty() {
        eprintln!("corpus regen-all: every candidate suite already has a baseline");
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
/// reproduces is exactly what this tier exists to report.
pub(crate) fn cmd_corpus_run_all(jobs: Option<usize>, only: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    let mut queue: Vec<SuiteId> = baselined_suites(&root)?
        .into_iter()
        .filter(|id| only.is_none_or(|pattern| id.qualified().contains(pattern)))
        .collect();
    queue.sort();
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
        dreamvm_test_toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;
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

/// Record one suite through a child `cargo xtask`, supervised.
///
/// Supervised because this thread blocks in `wait` for the length of a whole
/// suite, and an interrupt arriving in that window used to orphan the entire
/// subtree below it: `cargo`, the child `xtask`, its escript, and the BEAM
/// emulators the escript started. Its own process group means one signal
/// reaches all of them.
fn run_child_xtask(
    root: &Path,
    action: &str,
    qualified: &str,
) -> std::io::Result<std::process::ExitStatus> {
    let mut child = crate::reaper::SupervisedChild::spawn(
        Command::new("cargo")
            .args(["xtask", "corpus", action, qualified])
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )?;
    child.finish()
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

    // Materialise every corpus once, before any thread starts.
    let matrix = OtpMatrix::load(root)?;
    for corpus in &matrix.corpora {
        let _ = crate::upstream_corpus::materialize(root, corpus)?;
    }
    warm_package_builds(root, action, &queue)?;

    let jobs = jobs.unwrap_or_else(default_jobs).max(1);
    eprintln!(
        "corpus {action}-all: {} suite(s), {jobs} at a time",
        queue.len()
    );

    let total = queue.len();
    let pending = std::sync::Mutex::new(queue);
    let failures = std::sync::Mutex::new(Vec::<SuiteId>::new());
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
                    // The QUALIFIED name, so the child resolves the same
                    // suite this thread picked rather than re-searching by a
                    // basename that may name several.
                    let qualified = suite.qualified();
                    let outcome = run_child_xtask(root, action, &qualified);
                    let index = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    match outcome {
                        Ok(status) if status.success() => {
                            eprintln!("  [{index}/{total}] {suite}");
                        }
                        Ok(status) => {
                            eprintln!(
                                "  [{index}/{total}] {suite} FAILED (exit {:?})",
                                status.code()
                            );
                            failures.lock().expect("failure lock").push(suite);
                        }
                        Err(error) => {
                            eprintln!("  [{index}/{total}] {suite} FAILED to launch: {error}");
                            failures.lock().expect("failure lock").push(suite);
                        }
                    }
                }
            });
        }
    });

    let mut failures = failures.into_inner().expect("failure lock");

    // Re-run failures one at a time before reporting them.
    //
    // Measured: verifying 30 suites 8-way produced 3 divergences, and all of
    // them passed when re-run alone. Timetrap-marginal suites -- `small_SUITE`
    // compiling a module per case, `bif_SUITE` -- are decided by host load, and
    // a baseline recorded on a quiet host does not reproduce under a full one.
    //
    // Lowering the job count would trade a lot of speed for that, and would
    // still be a guess. Retrying serially distinguishes the two cases directly:
    // fails-under-load-but-passes-alone is a load artifact, fails-both-ways is a
    // real divergence. It costs a second run of only the suites that failed.
    if !failures.is_empty() {
        eprintln!(
            "corpus {action}-all: re-running {} suite(s) serially to separate load \
             artifacts from real divergences",
            failures.len()
        );
        let mut confirmed = Vec::new();
        for suite in failures {
            let retried = run_child_xtask(root, action, &suite.qualified());
            match retried {
                Ok(status) if status.success() => {
                    eprintln!("  {suite}: passed alone -- load artifact, not a divergence");
                }
                _ => confirmed.push(suite),
            }
        }
        failures = confirmed;
    }

    eprintln!(
        "corpus {action}-all: {} ok, {} not",
        total - failures.len(),
        failures.len()
    );
    if failures.is_empty() {
        return Ok(());
    }
    let listed = failures
        .iter()
        .map(SuiteId::qualified)
        .collect::<Vec<_>>()
        .join("\n  ");
    if action == "run" {
        // A baseline that no longer reproduces is the whole point of the tier.
        return Err(format!(
            "{} suite(s) diverge from their baseline:\n  {listed}",
            failures.len()
        ));
    }
    // Recording is different: a suite DREAM cannot run is a finding that needs
    // a human to classify, so naming them is the useful output rather than an
    // error that stops the rest of the harvest being usable.
    eprintln!("suites that could not be recorded:\n  {listed}");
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
