//! Run upstream conformance suites and compare per-case verdicts.
//!
//! The corpus tier answers one question: does DREAM behave the way the
//! upstream project's *own* test suite says it should? That is a stronger
//! oracle than a hand-authored differential, because those suites were written
//! by people who knew every corner of the surface, and they cover the class a
//! hand-authored test cannot reach -- the deviation nobody suspected.
//!
//! ## Per-case, never per-suite
//!
//! A suite-level pass/fail would let one known divergence hide fifty real
//! ones, so the baseline records a verdict per test case. A run compares
//! against that and reports both directions: a case that regressed, and a case
//! that started passing (which means the baseline owes an update and a
//! register row can close).
//!
//! ## The baseline is not a tombstone yard
//!
//! Upstream suites test C BEAM internals DREAM will never match, so some
//! divergences are permanent. Every recorded divergence therefore carries a
//! classification drawn from the parity register's own taxonomy, and an
//! `ADDRESS` entry that survives a toolchain bump is a review trigger. Without
//! that discipline the baseline quietly becomes the place parity bugs retire.
//!
//! ## A run has to prove it finished
//!
//! A truncated run records a genuine PREFIX of the suite: every case it reached
//! really did produce the verdict written down, and every case it never reached
//! is simply absent. Nothing about that file says so, so it reads as a small,
//! fully-agreeing suite -- and a regression that makes a run stop early reads as
//! an improvement. Completeness is therefore asked rather than assumed, by two
//! independent gates: the driver's own classification of what `ct:run_test/1`
//! returned, and the position of Common Test's `=elapsed_time` trailer in
//! `suite.log`. Either one failing records the run as an abort.
//!
//! Both gates are COMMON TEST gates, so they cover the OTP corpus and not the
//! ExUnit-driven Elixir and Phoenix ones: ExUnit writes no equivalent trailer,
//! and its completeness has to be decided from its own runner. The gap is real
//! and named rather than papered over -- see the ExUnit paths below, which
//! surface an emptied run only where `mix test` reports it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::oracle::workspace_root;
use crate::otp_matrix::OtpMatrix;

/// Where the committed per-case baselines live, one file per suite, under a
/// directory tree that mirrors the upstream corpus.
///
/// Per suite rather than one shared file: regenerating a single suite must not
/// be able to drop the others, and a per-suite file makes a re-record show up
/// in review as exactly the suite it touched.
///
/// MIRRORED rather than flat, because a basename is not an identity. Elixir
/// ships thirteen repeated `_test.exs` names across its apps
/// (`supervisor_test.exs` exists under both `lib/elixir/test` and
/// `lib/ex_unit/test`) and OTP five repeated `_SUITE.erl` names; a flat
/// `<basename>.toml` silently recorded whichever one the lookup happened to
/// reach first and let a second suite of the same name overwrite it. Phoenix
/// shares three more names with Elixir, so the collision crosses corpora too.
/// The path also answers the question a reader has when they open one of these
/// files: which project, and which suite.
const BASELINE_DIR: &str = "crates/dreamvm-cli/tests/oracles/corpus";

/// A suite's identity: which corpus it came from, and where in that corpus.
///
/// The pair is the identity. Nothing downstream searches for a suite by name
/// again once one of these exists, which is what removes the ambiguity rather
/// than merely reporting it.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct SuiteId {
    /// The corpus this suite belongs to: `otp`, `elixir`, or a package name.
    corpus: String,
    /// The suite file's path relative to that corpus's checkout root, with its
    /// extension (`lib/mix/test/mix/tasks/compile.elixir_test.exs`).
    path: String,
}

impl SuiteId {
    pub(crate) fn new(corpus: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            corpus: corpus.into(),
            path: path.into(),
        }
    }

    /// The suite file's basename -- what upstream, CT and ExUnit call it, and
    /// what a person types.
    fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The basename with its extension removed: the CT module name for an OTP
    /// suite, and the readable stem for an Elixir one.
    fn stem(&self) -> &str {
        let name = self.name();
        name.strip_suffix(".erl")
            .or_else(|| name.strip_suffix(".exs"))
            .unwrap_or(name)
    }

    /// A filesystem- and node-name-safe rendering of the whole identity, for
    /// work directories that must not collide between two same-named suites.
    fn slug(&self) -> String {
        format!("{}-{}", self.corpus, self.path)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }

    /// `<corpus>/<path>` -- how a suite is named in output and accepted on the
    /// command line.
    pub(crate) fn qualified(&self) -> String {
        format!("{}/{}", self.corpus, self.path)
    }

    fn baseline_path(&self, root: &Path) -> PathBuf {
        let stem = self
            .path
            .strip_suffix(".erl")
            .or_else(|| self.path.strip_suffix(".exs"))
            .unwrap_or(&self.path);
        root.join(BASELINE_DIR)
            .join(&self.corpus)
            .join(format!("{stem}.toml"))
    }
}

impl std::fmt::Display for SuiteId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.qualified())
    }
}

/// Turn what a person typed into exactly one suite.
///
/// Accepts the qualified form (`elixir/lib/mix/test/mix/tasks/foo_test.exs`),
/// a corpus-relative path, a basename, or a basename without its extension. A
/// name that matches more than one suite is an ERROR listing every match --
/// the old behaviour of sorting and taking the first is what let two different
/// `supervisor_test.exs` files share one baseline.
fn resolve_suite(root: &Path, arg: &str) -> Result<SuiteId, String> {
    let arg = arg.trim_end_matches('/');
    let candidates = candidate_suites(root)?;
    let mut matched: Vec<SuiteId> = Vec::new();
    for ids in candidates.values() {
        for id in ids {
            if arg == id.qualified() || arg == id.path || arg == id.name() || arg == id.stem() {
                matched.push(id.clone());
            }
        }
    }
    matched.sort();
    matched.dedup();
    match matched.len() {
        1 => Ok(matched.remove(0)),
        0 => Err(format!(
            "no suite matches {arg:?}; name it by basename or by \
             <corpus>/<path-in-corpus>"
        )),
        _ => Err(format!(
            "{arg:?} is ambiguous -- it names {} suites. Pass one of:\n  {}",
            matched.len(),
            matched
                .iter()
                .map(SuiteId::qualified)
                .collect::<Vec<_>>()
                .join("\n  ")
        )),
    }
}

/// Every suite that has a committed baseline, read from the files themselves.
///
/// `regen-canonical` regenerates whatever is committed rather than a list it
/// carries separately: a hand-maintained roster is a second place to forget a
/// suite, and the failure is silent -- a stale baseline that no bump refreshes.
/// The suite name comes from inside the file because the filename is lossy
/// (`atom_test.toml` is the baseline for `atom_test.exs`).
pub(crate) fn baselined_suites(root: &Path) -> Result<Vec<SuiteId>, String> {
    let dir = root.join(BASELINE_DIR);
    let mut files = Vec::new();
    collect_baseline_files(&dir, &mut files)?;
    let mut suites = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        let parsed: toml::Value =
            toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
        // Provenance comes from INSIDE the file, not from where it sits. The
        // directory carries the same information, but a file that has been
        // moved by hand should say so rather than quietly re-attribute itself
        // to its new neighbours.
        let field = |key: &str| parsed.get(key).and_then(toml::Value::as_str);
        let (Some(corpus), Some(suite_path)) = (field("corpus"), field("suite_path")) else {
            return Err(format!(
                "{} has no `corpus` / `suite_path` provenance; re-record it with \
                 `cargo xtask corpus regen <suite>`",
                path.display()
            ));
        };
        suites.push(SuiteId::new(corpus, suite_path));
    }
    suites.sort();
    Ok(suites)
}

/// Every `.toml` under the baseline tree, at any depth.
fn collect_baseline_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // No baselines committed yet is not an error; there is nothing to regen.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("reading {}: {error}", dir.display())),
    };
    for entry in entries {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", dir.display()))?
            .path();
        if path.is_dir() {
            collect_baseline_files(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
            out.push(path);
        }
    }
    Ok(())
}

/// One case's outcome, normalised across engines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verdict {
    Ok,
    Failed,
    Skipped,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.starts_with("ok") {
            Self::Ok
        } else if text.starts_with("skipped") || text.contains("skip") {
            Self::Skipped
        } else {
            Self::Failed
        }
    }
}

/// Why one engine's run stopped before it reached the end of the suite.
///
/// Named rather than folded into a free-text message because the distinction is
/// the first thing a reader wants: a timeout is a liveness defect in DREAM, a
/// non-zero exit is usually a crash or a refused boot, and a harness error is
/// this tool's own problem rather than the VM's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AbortReason {
    /// The run exceeded the wall budget and was killed.
    Timeout,
    /// The run crossed the resident-set ceiling and was killed.
    OutOfMemory,
    /// The run ended on its own, with a non-zero status.
    Exit,
    /// The run ended on its own, reporting success, having stopped before it
    /// reached the end of the suite.
    ///
    /// The one abort nothing else can catch, and the only one that used to be
    /// recorded as a clean baseline: the process exits zero, the log holds a
    /// genuine PREFIX of the suite's cases, every one of them agrees with the
    /// oracle, and the file claims the suite passed. A regression that makes a
    /// run stop early therefore read as an IMPROVEMENT -- fewer divergences,
    /// fewer cases, no marker -- which is the failure mode that matters most to
    /// anyone using corpus numbers as evidence that a change broke nothing.
    Truncated,
    /// The harness could not drive the run to a verdict at all.
    Harness,
}

impl AbortReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::OutOfMemory => "out-of-memory",
            Self::Exit => "exit",
            Self::Truncated => "truncated",
            Self::Harness => "harness-error",
        }
    }
}

/// Both ends of an over-long abort detail, with the gap named.
///
/// Named rather than silently cut, because a reader who cannot tell an elision
/// from the whole message will read the head as the entire error.
fn trim_abort_detail(detail: &str) -> String {
    let total = detail.chars().count();
    if total <= ABORT_DETAIL_HEAD + ABORT_DETAIL_TAIL {
        return detail.to_owned();
    }
    let head_end = detail
        .char_indices()
        .nth(ABORT_DETAIL_HEAD)
        .map_or(detail.len(), |(at, _)| at);
    let tail_start = detail
        .char_indices()
        .rev()
        .nth(ABORT_DETAIL_TAIL)
        .map_or(0, |(at, _)| at);
    let elided = total - ABORT_DETAIL_HEAD - ABORT_DETAIL_TAIL;
    format!(
        "{}\n\n[... {elided} characters elided ...]\n\n{}",
        detail[..head_end].trim_end(),
        detail[tail_start..].trim_start()
    )
}

/// One engine's run that did not finish.
///
/// Carried out of the runner as a VALUE rather than raised as an error, because
/// an abort is a measurement about the suite. Raised, it took the whole record
/// with it: `corpus regen` wrote a file only when both engines completed, so the
/// suites with the most to say were the ones with nowhere to say it.
pub(crate) struct Abort {
    engine: Engine,
    reason: AbortReason,
    /// What the harness saw, trimmed to what a person can read in a baseline.
    detail: String,
}

/// How much of the END of a killed run's output is worth keeping.
///
/// A suite that dies after twenty minutes prints megabytes of progress first,
/// and the last thing it managed to say is where it got to.
const ABORT_DETAIL_TAIL: usize = 2000;

/// How much of the BEGINNING is worth keeping.
///
/// The tail alone threw away the one line that named the cause. DREAM's
/// boot-eval wedge renders as `driver wedged after the run queue drained,
/// waiting on <waiter>` followed by a snapshot of every live process -- the
/// waiter is the whole diagnosis and the snapshot is a process table that reads
/// nearly identically from one wedged suite to the next. Three recorded aborts
/// spent their entire 2000-character tail on that table and dropped the waiter,
/// so each says a suite wedged without saying on what.
///
/// Smaller than the tail because a head is worth having, not worth much: what
/// it has to cover is a first line or two, not a run.
const ABORT_DETAIL_HEAD: usize = 600;

impl Abort {
    fn new(engine: Engine, reason: AbortReason, detail: impl Into<String>) -> Self {
        let detail: String = detail.into();
        Self {
            engine,
            reason,
            detail: trim_abort_detail(detail.trim()),
        }
    }

    /// The abort a bounded command's failure describes.
    fn from_bounded(engine: Engine, error: &crate::BoundedCommandError) -> Self {
        let reason = match error {
            crate::BoundedCommandError::TimedOut { .. } => AbortReason::Timeout,
            crate::BoundedCommandError::OutOfMemory { .. } => AbortReason::OutOfMemory,
            crate::BoundedCommandError::Io(_) => AbortReason::Harness,
        };
        Self::new(engine, reason, error.to_string())
    }
}

/// Ceiling for a suite with no recorded budget yet.
///
/// Only used while recording. A routine run enforces the budget the baseline
/// carries, which is derived from what the suite actually took.
const UNBUDGETED_CEILING: Duration = Duration::from_secs(45 * 60);

/// Floor for a recorded budget, so a fast suite still tolerates a loaded host.
const MIN_BUDGET: Duration = Duration::from_secs(120);

pub(crate) fn cmd_corpus(args: &[String]) -> Result<(), String> {
    let root = workspace_root()?;
    let action = args.first().map(String::as_str);
    let suite = args.get(1).map(String::as_str);
    match action {
        Some("run") => {
            let suite = suite.ok_or("usage: cargo xtask corpus run <suite>")?;
            let suite = resolve_suite(&root, suite)?;
            // A partial record is not a comparison target, so the suite is not
            // run at all. Checked BEFORE the run rather than at the comparison,
            // because the alternative is spending the suite's whole budget to
            // rediscover that there is nothing to compare against.
            if let Some(summary) = partial_record_summary(&root, &suite)? {
                eprintln!(
                    "corpus: {suite} has only a PARTIAL record ({summary}), so there is nothing \
                     to verify. Fix the abort and re-record with `cargo xtask corpus regen \
                     {suite}`."
                );
                return Ok(());
            }
            // A suite that hangs must fail as a suite, not as a hung xtask.
            // `lists_SUITE` once took minutes on DREAM for one BIF at 115x, and
            // `gen_tcp_misc_SUITE` carries a 20-minute timetrap on a single
            // case, so "it is still going" is not a distinguishable state.
            let budget = recorded_budget(&root, &suite)?.unwrap_or(UNBUDGETED_CEILING);
            let observed = dispatch(&root, &suite, Engine::Dream, budget)?;
            // A verification run that aborts is a regression, not a new record:
            // `run` never writes, so saying what happened is the whole job.
            if let Some(abort) = observed.aborted {
                return Err(format!(
                    "corpus: {suite} did not finish under {} ({}):\n{}",
                    engine_label(abort.engine),
                    abort.reason.as_str(),
                    abort.detail
                ));
            }
            compare_to_baseline(&root, &suite, &observed.log)
        }
        Some("regen") => {
            let suite = suite.ok_or("usage: cargo xtask corpus regen <suite>")?;
            let suite = resolve_suite(&root, suite)?;
            let otp = dispatch(&root, &suite, Engine::CBeam, UNBUDGETED_CEILING)?;
            let dream = dispatch(&root, &suite, Engine::Dream, UNBUDGETED_CEILING)?;
            // Budget from the slower engine with generous headroom: the point
            // is to catch a hang, not to police a slow host.
            let budget = (otp.took.max(dream.took) * 3).max(MIN_BUDGET);
            let aborts: Vec<Abort> = otp.aborted.into_iter().chain(dream.aborted).collect();
            write_baseline(&root, &suite, &otp.log, &dream.log, budget, &aborts)
        }
        // Named `reap` rather than folded into the runs alone because a leak
        // survives the run that made it: the runs sweep their OWN work
        // directory, and this sweeps every one of them at once, which is what
        // someone looking at an unexplained load average needs.
        Some("reap") => cmd_corpus_reap(&root, &args[1..]),
        _ => Err(
            "usage: cargo xtask corpus <run|regen> <suite> | corpus reap [--check] \
                  [--all-slots | <dir>...]"
                .to_owned(),
        ),
    }
}

/// The directory every corpus work tree lives under.
///
/// The whole identity of a corpus child, for the signature scan: it is a
/// per-worktree target path, so a sweep cannot reach another worktree's run.
fn corpus_run_dir(root: &Path) -> PathBuf {
    crate::target_dir(root).join(CORPUS_RUN_DIR_NAME)
}

/// The component every corpus work tree sits under, in every worktree.
///
/// Named once because `corpus reap --all-slots` recognises another worktree's
/// root by this component alone; the two uses have to agree or the host-wide
/// sweep quietly finds nothing.
const CORPUS_RUN_DIR_NAME: &str = "corpus-run";

/// Report -- and by default kill -- corpus processes left by an earlier run.
///
/// An interrupted harvest used to leave BEAM emulators running against work
/// directories nothing owned any more: one `dreamvm` escript at 96% CPU for 53
/// minutes, `run_erl` and distribution emulators up to 4.7 hours old. They are
/// invisible until someone reads a process table, and until then their cost is
/// charged to whoever measures next. `--check` reports without killing, for a
/// caller that wants to look before acting.
///
/// # Scope
///
/// With no directory named, this worktree's own `corpus-run`. That is the right
/// default and the wrong ceiling: the leftovers are charged to the whole host,
/// and a worktree cannot read a sibling's target directory to name it. So
/// `--all-slots` discovers every `corpus-run` directory a live process names,
/// wherever it is, and explicit directories cover the case where someone has
/// read a process table and knows exactly which root to clear.
///
/// # What this cannot tell apart
///
/// Whole-directory, so a leftover and a corpus run somebody is deliberately
/// running right now look identical. Within one worktree that was already true
/// and cost nothing, because two concurrent corpus commands there collide over
/// the work trees anyway. Across slots it is a real hazard: `--all-slots` will
/// kill a sibling's live run. Look with `--check` first whenever another slot
/// might be working.
fn cmd_corpus_reap(root: &Path, args: &[String]) -> Result<(), String> {
    let check_only = args.iter().any(|arg| arg == "--check");
    let all_slots = args.iter().any(|arg| arg == "--all-slots");
    let named: Vec<PathBuf> = args
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .map(PathBuf::from)
        .collect();
    if all_slots && !named.is_empty() {
        return Err(
            "corpus reap: --all-slots discovers the roots, so it cannot also be given them"
                .to_owned(),
        );
    }
    let dirs = if all_slots {
        let discovered = crate::reaper::work_roots_named(CORPUS_RUN_DIR_NAME);
        if discovered.is_empty() {
            eprintln!("corpus reap: no live process names a {CORPUS_RUN_DIR_NAME} directory");
            return Ok(());
        }
        discovered
    } else if named.is_empty() {
        vec![corpus_run_dir(root)]
    } else {
        named
    };
    let where_ = dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");

    let orphans = crate::reaper::orphans_under_any(&dirs);
    if orphans.is_empty() {
        eprintln!("corpus reap: nothing left over under {where_}");
        return Ok(());
    }
    if check_only {
        let listed = orphans
            .iter()
            .map(|orphan| format!("  {orphan}"))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "{} corpus process(es) from an earlier run are still running under \
             {where_}:\n{listed}\n\
             Run `cargo xtask corpus reap` to kill them.",
            orphans.len(),
        ));
    }
    let killed = crate::reaper::reap_orphans_under_any(&dirs);
    eprintln!("corpus reap: killed {killed} leftover process(es)");
    Ok(())
}

/// The wall budget a committed baseline recorded for this suite, if any.
pub(crate) fn recorded_budget(root: &Path, suite: &SuiteId) -> Result<Option<Duration>, String> {
    let path = suite.baseline_path(root);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let parsed: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    Ok(parsed
        .get("budget_secs")
        .and_then(toml::Value::as_integer)
        .map(|secs| Duration::from_secs(secs.max(1).unsigned_abs())))
}

/// A runner's answer: the verdicts it recovered, and the abort that stopped it.
///
/// `Some(abort)` alongside a non-empty map is the interesting case, and the
/// reason this is a pair rather than an either: a suite killed at case 400 of
/// 500 is carrying 400 real measurements, and throwing them away to report the
/// abort loses more than it says.
type RunOutcome = (SuiteLog, Option<Abort>);

/// One engine's whole answer for one suite.
struct EngineRun {
    log: SuiteLog,
    /// Wall time, which is what the recorded hang budget is derived from.
    took: Duration,
    /// `None` when the run reached the end of the suite.
    aborted: Option<Abort>,
}

/// Route a suite to the runner its project uses.
///
/// An OTP suite is a Common Test `_SUITE` module; an Elixir suite is an ExUnit
/// `.exs` script. They share the baseline format and the per-case discipline,
/// not the harness.
fn dispatch(
    root: &Path,
    suite: &SuiteId,
    engine: Engine,
    budget: Duration,
) -> Result<EngineRun, String> {
    let started = Instant::now();
    let (log, aborted) = match suite.corpus.as_str() {
        "elixir" => run_elixir_suite(root, suite, engine, budget),
        "otp" => run_suite(root, suite, engine, budget),
        // A baselined ecosystem package, verified through the same harness
        // that recorded it rather than a second one that could drift from it.
        package => run_package_suite(root, suite, package, engine),
    }?;
    Ok(EngineRun {
        log,
        took: started.elapsed(),
        aborted,
    })
}

/// Drive one baselined ecosystem-package test file.
///
/// The corpus tier's per-suite wall budget is deliberately not applied: `mix
/// test` on a package project spends most of its time compiling that project's
/// own dependencies, which those budgets were never calibrated for.
fn run_package_suite(
    root: &Path,
    suite: &SuiteId,
    package_name: &str,
    engine: Engine,
) -> Result<RunOutcome, String> {
    let packages = crate::ecosystem::load(root)?;
    let package = packages
        .iter()
        .find(|package| package.name == package_name)
        .ok_or_else(|| {
            format!("corpus {package_name:?} is not a package in ecosystem-matrix.toml")
        })?;
    if package.tier != "baselined" {
        return Err(format!(
            "package {package_name} is `{}` tier, so it has no per-case baseline to run \
             against; use `cargo xtask ecosystem run {package_name}`",
            package.tier
        ));
    }
    let project = crate::ecosystem::package_project(root, package)?;
    let elixir =
        dreamvm_test_toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;
    // Resolve the package's own deps before compiling it. `corpus-regen-all`
    // does this in `warm_package_builds` before the fan-out, and ONE suite went
    // without: `cargo xtask corpus regen <package-suite>` reached
    // `compile_package` against an unfetched project and recorded `the
    // dependency is not available` as a per-suite abort. The suite never ran,
    // and the baseline said so in the engine's voice.
    //
    // Recorded rather than raised, and classified as the harness rather than
    // the engine. Raising it would make an absent network a hard error where
    // today it is a recorded abort, and an abort is the more useful of the two
    // when the tier's own message says this "fetches from Hex and needs network
    // access" -- there is nothing to fix in the tree. But `AbortReason::Exit`
    // would blame whichever engine happened to arrive first for a step that
    // runs on C BEAM for BOTH of them (see `fetch_package_deps`), so it is
    // `Harness`: the run could not be driven to a verdict at all.
    //
    // `corpus-regen-all` keeps its hard error in `warm_package_builds` because
    // that runs BEFORE any suite is recorded: failing there costs one message,
    // where failing here N times would commit N partial baselines.
    if let Err(error) = crate::ecosystem::fetch_package_deps(package, &project, &elixir) {
        return Ok((
            SuiteLog::verdicts_only(BTreeMap::new()),
            Some(Abort::new(engine, AbortReason::Harness, error)),
        ));
    }
    // Outside the timing, deliberately. This engine compiles its own tree, and
    // on a cold root that is the whole project; timed, it would be recorded as
    // this one suite's cost. Warm, it costs about a second.
    //
    // A compile that fails under one engine and not the other is an abort with
    // nothing recovered rather than a hard error, for the same reason a killed
    // run is: it is data about the suite, and a hard error would leave the
    // corpus with no entry to hold it. Everything ABOVE this point is manifest
    // and toolchain resolution, which is the harness being misconfigured rather
    // than the suite saying anything, so those stay errors.
    if let Err(error) =
        crate::ecosystem::compile_package(root, package, &project, &elixir, engine_label(engine))
    {
        return Ok((
            SuiteLog::verdicts_only(BTreeMap::new()),
            Some(Abort::new(engine, AbortReason::Exit, error)),
        ));
    }
    match crate::ecosystem::run_package_file(
        root,
        package,
        &project,
        &elixir,
        engine_label(engine),
        &suite.path,
    ) {
        Ok((verdicts, _)) => Ok((SuiteLog::verdicts_only(verdicts), None)),
        Err(error) => Ok((
            SuiteLog::verdicts_only(BTreeMap::new()),
            Some(Abort::new(engine, AbortReason::Harness, error)),
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Engine {
    CBeam,
    Dream,
}

/// Lay out a work directory, compile the suite, and drive `ct:run_test/1`.
///
/// The suite is compiled once per engine into its own directory so the two
/// runs cannot share `.beam` output or a CT log tree.
fn run_suite(
    root: &Path,
    suite: &SuiteId,
    engine: Engine,
    budget: Duration,
) -> Result<RunOutcome, String> {
    // The CT module name, which is the suite file's stem.
    let module = suite.stem();
    let matrix = OtpMatrix::load(root)?;
    let corpus_entry = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == "otp")
        .ok_or("otp-matrix.toml has no [canonical.corpus.otp]")?;
    let corpus = crate::upstream_corpus::materialize(root, corpus_entry)?;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().map_err(|e| e.to_string())?;
    // The reference side must be the real C BEAM; DREAM ships an `erl` under
    // the same name and would otherwise be compared against itself.
    otp.require_canonical_beam().map_err(|e| e.to_string())?;

    // Keyed by the WHOLE identity, so two same-named suites from different
    // directories cannot share a work tree.
    let work = crate::target_dir(root).join("corpus-run").join(format!(
        "{}-{}",
        suite.slug(),
        engine_label(engine)
    ));
    // Anything still running against this work tree belongs to a previous run
    // of THIS suite and engine: the directory is about to be deleted under it.
    // Scoped to the one directory rather than to `corpus-run` as a whole so a
    // suite running under `regen-all` cannot reap its siblings.
    crate::reaper::reap_orphans_under(&work);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("logs"))
        .map_err(|e| format!("creating {}: {e}", work.display()))?;

    // Copy the suite plus its sibling helpers and data directory: OTP suites
    // reference `_data` through `data_dir`, and several call helper modules
    // that live beside them.
    let suite_file = corpus.join(&suite.path);
    let suite_dir = suite_file
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", suite.path))?
        .to_path_buf();
    if !suite_file.is_file() {
        return Err(format!(
            "{} is not in the materialized OTP corpus",
            suite.path
        ));
    }
    let source = read_source(&suite_file)?;
    // A suite driven by `ct_property_test` needs two things the plain recipe
    // does not supply: the tool itself on the code path, and the sibling
    // `property_test` directory whose modules `ct_property_test:init_per_suite/1`
    // compiles. Without either it returns `{skip, ...}` for the whole suite --
    // symmetrically, on both engines, so nothing in the comparison notices.
    let needs_property_tool = suite_needs_property_tool(&source);
    // The manifest's other corpus paths, for the helpers upstream shares across
    // applications.
    let helper_dirs: Vec<PathBuf> = corpus_entry
        .paths
        .iter()
        .map(|path| corpus.join(path))
        .filter(|dir| *dir != suite_dir && dir.is_dir())
        .collect();
    let shared_helpers =
        copy_suite_inputs(&suite_dir, &helper_dirs, module, &work, needs_property_tool)?;
    // `ts_install_cth` is OTP's own test-framework hook, declared by most
    // suites in `suite/0`. Without it CT refuses to start the suite at all.
    let ts_hook = corpus.join("lib/common_test/test_server/ts_install_cth.erl");
    if ts_hook.is_file() {
        copy_into(&ts_hook, &work)?;
    }

    let erlc = otp.executable("erlc").map_err(|e| e.to_string())?;
    for source in sorted_erl_sources(&work)? {
        // A helper whose `-module` declaration disagrees with its file name is
        // not broken, it is the fixture. `code_SUITE` ships `code_a_test.erl`
        // declaring `-module(code_b_test)` precisely so it can test what the
        // loader does with that mismatch, and compiles it itself at run time
        // with the options the case wants. Pre-compiling it here fails, and
        // failing the suite for it cost `code_SUITE` its entire baseline: the
        // one suite in the corpus that had no entry of any kind.
        //
        // Skipping is safe because the mismatch is exactly what makes it
        // uncompilable to this path, so no suite can be depending on us having
        // compiled it.
        if let Some(declared) = declared_module(&source)
            && Some(declared.as_str()) != source.file_stem().and_then(|stem| stem.to_str())
        {
            continue;
        }
        let status = Command::new(&erlc)
            .arg("-o")
            .arg(&work)
            .arg(&source)
            .current_dir(&work)
            .status()
            .map_err(|e| format!("erlc {}: {e}", source.display()))?;
        if !status.success() {
            return Err(format!("erlc failed on {}", source.display()));
        }
    }

    // Built with the reference `erlc` for BOTH engines, exactly as the suite
    // itself is: the tool is part of the fixture, so compiling it twice would
    // make the two runs disagree about the code under test rather than about
    // the engine running it.
    let property_tool = if needs_property_tool {
        property_tool_ebin(root, &erlc)?
    } else {
        // Tells the driver there is no tool path to add.
        PathBuf::from("-")
    };

    std::fs::write(work.join("run.escript"), DRIVER).map_err(|e| format!("writing driver: {e}"))?;

    let mut command = match engine {
        Engine::CBeam => {
            let mut c = Command::new(otp.executable("escript").map_err(|e| e.to_string())?);
            c.arg(work.join("run.escript"));
            c
        }
        Engine::Dream => {
            let mut c = Command::new(dream_binary(root)?);
            c.arg("escript").arg(work.join("run.escript"));
            c
        }
    };
    // A private epmd on a free port, torn down with the run, for the suites
    // that need one. Sharing the host's epmd would let two corpus runs -- or a
    // corpus run and an unrelated node -- collide on a registered name. The
    // recipe is the one `dream_ct_peer_diff` already proves works.
    let needs_distribution = suite_needs_distribution(&source)
        || shared_helpers.iter().any(|helper| {
            // A shared helper can be the only thing that reaches for a peer:
            // `io_proto_SUITE` never names one, and every case it has runs
            // through `rtnode:run/1`, which opens with `?CT_PEER`. Without this
            // those cases fail `{not_alive, ...}` on the ORACLE.
            suite_needs_distribution(helper)
        });
    let epmd = if needs_distribution {
        // Retries its port: several suites harvesting at once can be handed the
        // same "free" port between choosing it and binding it.
        Some(
            dreamvm_test_toolchain::SpawnedEpmd::start_on_free_port(&otp, 8, false)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    // Distinct per engine so the two runs of the same suite never share a node
    // name, and per suite so concurrent suites do not either.
    let node_name = if needs_distribution {
        format!(
            "corpus_{}_{}",
            sanitise_node_part(&suite.slug()),
            engine_label(engine)
        )
    } else {
        // Tells the driver to stay non-distributed.
        "-".to_owned()
    };
    command
        .arg(&work)
        .arg(module)
        .arg(work.join("logs"))
        .arg(&node_name)
        .arg(CORPUS_COOKIE)
        .arg(&property_tool)
        .envs(
            epmd.as_ref()
                .map(|(_, port)| ("ERL_EPMD_PORT", port.to_string())),
        )
        .envs(needs_distribution.then(|| ("ERL_FLAGS", format!("-setcookie {CORPUS_COOKIE}"))))
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        // Equalise the launcher identity across engines. `erlexec` reads
        // PROGNAME from the environment and falls back to "erl", so OTP's
        // escript presents as `erl` while DREAM's presents as `dreamvm` --
        // a difference in how the harness starts them, not in the VM.
        // `argparse:format_help/2` compares `progname` against the command
        // path head, so leaving it unequal makes a suite fail for the
        // launcher's name. Set it explicitly on both sides so any remaining
        // asymmetry is DREAM's.
        .env("PROGNAME", "erl")
        // Give the suite its own tmux server, and cut its inherited link to the
        // developer's.
        //
        // `shell_test_lib:start_tmux/1` (`lib/kernel/test`) opens with a bare
        // `tmux kill-session`, no `-t`, through `os:cmd`. With no target tmux
        // kills the CURRENT session, and `TMUX` inherited from whoever launched
        // the harness is what makes "current" mean the terminal a developer is
        // sitting in. It then creates a replacement detached session, so the
        // visible result is one session dying and a differently-named one
        // appearing. `interactive_shell_SUITE` and `io_ansi_SUITE` both reach
        // it through `init_per_suite`.
        //
        // Unsetting `TMUX` alone is not enough: tmux would still resolve a bare
        // `kill-session` against the default socket, which is the developer's
        // server. `TMUX_TMPDIR` moves the socket itself, so the suite gets a
        // private server whose only session is the one it created.
        .env("TMUX_TMPDIR", private_tmux_tmpdir()?)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .current_dir(&work);
    let aborted = match crate::run_command_bounded(&mut command, budget) {
        Err(error) => Some(Abort::from_bounded(engine, &error)),
        Ok(output) if !output.status.success() => Some(Abort::new(
            engine,
            AbortReason::Exit,
            format!(
                "exited {:?}:\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            ),
        )),
        // GATE A -- the driver's own verdict on whether `ct:run_test/1`
        // returned a finished run. A zero exit says only that the escript
        // reached its bounded `erlang:halt/2`, which it does unconditionally.
        Ok(output) => driver_verdict(&output.stdout).map(|reported| {
            Abort::new(
                engine,
                AbortReason::Truncated,
                format!(
                    "exited 0, but Common Test did not report a finished run: {reported}\n{}",
                    String::from_utf8_lossy(&output.stderr)
                ),
            )
        }),
    };

    // Read the log whatever happened. Common Test appends `=case` / `=result`
    // pairs as the suite runs, so the log of a killed run is exactly the prefix
    // that did complete -- which is the whole reason an abort can still be
    // recorded honestly instead of thrown away.
    let parsed = match parse_suite_log(&work.join("logs")) {
        Ok(parsed) => parsed,
        // A run that finished and produced no log at all is the harness being
        // broken, not the suite saying something, so it stays an error.
        Err(error) if aborted.is_none() => return Err(error),
        Err(_) => return Ok((SuiteLog::verdicts_only(BTreeMap::new()), aborted)),
    };
    let CtRunLog {
        log,
        unfinished_tail,
    } = parsed;
    // GATE B -- the log's own trailer, and the stronger of the two, because
    // `ct:run_test/1` can return a perfectly ordinary `{Ok,Failed,{US,AS}}`
    // tuple for a run whose controller died under it. Only consulted when
    // nothing else already found an abort, so a timeout stays a timeout rather
    // than being relabelled by the log it left behind.
    let aborted = aborted.or_else(|| {
        unfinished_tail.map(|tail| {
            Abort::new(
                engine,
                AbortReason::Truncated,
                format!(
                    "Common Test's suite.log does not end on its `=elapsed_time` trailer, so \
                     the run stopped before the suite did; {} case(s) recovered. The log's \
                     last lines:\n{tail}",
                    log.verdicts.len()
                ),
            )
        })
    });
    Ok((log, aborted))
}

/// The `ct_result|` line the driver prints, when it says the run did NOT
/// finish; `None` when the driver reported a finished run.
///
/// The driver classifies its own return value in Erlang, so this reads back a
/// decision rather than re-deciding it: see [`DRIVER`].
///
/// A missing line is itself a report. The driver prints it unconditionally
/// between `ct:run_test/1` returning and its halt, so an exit-zero run with no
/// such line stopped the emulator before Common Test was done -- which several
/// upstream suites can do to themselves through `init:stop/0`.
fn driver_verdict(stdout: &[u8]) -> Option<String> {
    let stdout = String::from_utf8_lossy(stdout);
    let Some(line) = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(DRIVER_SENTINEL))
    else {
        return Some(format!("the driver never printed `{DRIVER_SENTINEL}`"));
    };
    line.strip_prefix("incomplete|")
        .map(|term| format!("`ct:run_test/1` returned {term}, which is not a finished run's tally"))
}

/// The prefix the driver prints its classification behind.
const DRIVER_SENTINEL: &str = "ct_result|";

/// Cookie shared by the corpus origin and any peer it starts.
///
/// Explicit rather than the user's `~/.erlang.cookie`: `peer` inherits only the
/// `args` it is handed, and a run must not depend on -- or disturb -- whatever
/// the developer's home cookie happens to be.
const CORPUS_COOKIE: &str = "dream_corpus_cookie";

/// A node-name-safe rendering of a suite name.
fn sanitise_node_part(suite: &str) -> String {
    suite
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// A TOML basic-string key for a case name.
///
/// Case names are arbitrary text, and ExUnit's contain quotes verbatim:
/// `test parse/1 works with "file" scheme`. Wrapping such a name in quotes
/// without escaping produces a file that will not parse, which takes out every
/// command that reads baselines -- coverage, status, the run itself.
fn toml_key(name: &str) -> String {
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// The body of a TOML multi-line basic string, escaped so it survives a
/// round trip.
///
/// Classification notes quote what DREAM actually did, and what DREAM did is
/// often a regex (`\X`), an escape (`\n`) or a binary literal, so a note
/// carrying a backslash is the normal case rather than an exotic one. A
/// multi-line basic string interprets backslash escapes, so writing such a
/// note verbatim produces a file TOML will not parse -- and because
/// `write_baseline` READS the previous notes and writes them back, an
/// unescaped note breaks on the NEXT re-record rather than on the one that
/// wrote it. That failure takes out every command that reads baselines, which
/// is the same reason `toml_key` above escapes.
///
/// A literal string (`'''`) would avoid the escaping, but it cannot contain
/// an apostrophe, and notes are prose.
///
/// Control characters are escaped for the same reason and a sharper one: TOML
/// forbids them raw in a basic string, and the bodies written through here are
/// no longer only hand-written prose. A partial record embeds what a killed
/// engine last printed, and a BEAM emitting a crash report writes ANSI escapes
/// and carriage returns into it. One `\x1b` would produce a baseline that
/// nothing in this module can read -- including the next re-record, which is
/// the failure mode that makes this expensive rather than obvious.
fn toml_multiline(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for ch in body.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            // Newline and tab are legal raw, and a newline is load-bearing:
            // this is a multi-line string precisely so output keeps its shape.
            '\n' | '\t' => out.push(ch),
            control if control.is_control() => {
                out.push_str(&format!("\\u{:04X}", control as u32));
            }
            _ => out.push(ch),
        }
    }
    out.replace("\"\"\"", "\\\"\\\"\\\"")
}

/// Split an absolute suite path into the app directory to run from and the
/// path relative to it.
///
/// The app is the directory holding the `test/` the file lives under, because
/// that is where its `test_helper.exs` and fixtures are.
fn split_at_test_root(corpus: &Path, file: &Path) -> Option<(PathBuf, String)> {
    let relative = file.strip_prefix(corpus).ok()?;
    let parts: Vec<_> = relative.components().collect();
    let test_at = parts
        .iter()
        .position(|part| part.as_os_str() == "test" || part.as_os_str() == "scripts")?;
    let app: PathBuf = corpus.join(parts[..test_at].iter().collect::<PathBuf>());
    let rest: PathBuf = parts[test_at..].iter().collect();
    Some((app, rest.to_string_lossy().into_owned()))
}

/// Whether a suite needs a distributed origin.
///
/// Starting distribution unconditionally is not free: a suite that never asks
/// for a peer still ends up with `net_kernel`, `rpc` and `socket_registry`
/// alive, and DREAM then fails to halt -- `driver wedged after the run queue
/// drained` -- taking the whole run down after every case has already passed.
/// `op_SUITE`, `small_SUITE`, `list_bif_SUITE` and `num_bif_SUITE` all
/// complete cleanly without it and all wedge with it, verified by running the
/// same work directory both ways.
///
/// So distribution is opt-in per suite, driven by what the suite actually
/// reaches for. That is also the smaller setup for the suites that need none.
///
/// The wedge itself is a DREAM defect and is recorded as one; this only stops
/// the harness provoking it where the suite never asked for distribution.
///
/// Applied to the suite and to the helpers it reaches for across applications,
/// and deliberately not to every sibling helper beside it. `kernel_test_lib`
/// carries `test_server:start_node` and is dragged in by nearly every
/// `lib/kernel/test` suite, so scanning siblings too would start a node for 33
/// suites whose cases never ask for one, on the back of code they never call.
fn suite_needs_distribution(source: &str) -> bool {
    const MARKERS: [&str; 5] = [
        "?CT_PEER",
        "peer:start",
        "test_server:start_node",
        "?START_NODE",
        "ct_slave:",
    ];
    MARKERS.iter().any(|marker| source.contains(marker))
}

/// Whether this suite drives its cases through a property-based testing tool.
///
/// `ct_property_test:init_tool/1` searches the code path for `eqc`, `proper`
/// or `triq` and returns `{skip, "No property testing tool found"}` when it
/// finds none. That skip lands on every case in the suite -- or every case in
/// the property group, for the suites that only use it for one group -- and it
/// lands identically on both engines, so the comparison sees no divergence and
/// the baseline records silence as though it were coverage.
///
/// Detected from the source rather than the suite name because the property
/// groups inside `array_SUITE`, `json_SUITE` and `shell_docs_SUITE` are not
/// named `*_property_test_SUITE`.
fn suite_needs_property_tool(source: &str) -> bool {
    source.contains("ct_property_test")
}

/// Materialize and build the property testing tool, returning its `ebin`.
///
/// Cached beside the corpora and keyed by commit, so the build happens once per
/// checkout per pin. The rename is what makes concurrent suite runs safe:
/// several `corpus run-all` workers can reach this at the same time, and each
/// compiles into a private directory that is published atomically. A worker
/// that loses the race throws its copy away rather than writing into a
/// directory another worker is already reading.
fn property_tool_ebin(root: &Path, erlc: &Path) -> Result<PathBuf, String> {
    let matrix = OtpMatrix::load(root)?;
    let tool = matrix.corpus_tool("proper")?;
    let checkout = crate::upstream_corpus::materialize_repo(
        root,
        &tool.name,
        &tool.repo,
        &tool.commit,
        &tool.paths,
    )?;
    let ebin = checkout.join("ebin");
    if ebin.join("proper.beam").is_file() {
        return Ok(ebin);
    }

    let staging = checkout.join(format!("ebin.building.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("creating {}: {e}", staging.display()))?;
    let include = checkout.join("include");
    let compile = |sources: &[PathBuf]| -> Result<(), String> {
        let status = Command::new(erlc)
            .arg("-pa")
            .arg(&staging)
            .arg("-I")
            .arg(&include)
            .arg("-o")
            .arg(&staging)
            .arg("+debug_info")
            .args(sources)
            .current_dir(&checkout)
            .status()
            .map_err(|e| format!("erlc on the property tool: {e}"))?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| "erlc failed building the property tool".to_owned())
    };
    // `vararg` is a parse transform PropEr's own `proper_gen` applies, so it
    // has to exist as a `.beam` before the rest of the sources compile. This
    // is upstream's `erl_first_files` restated for a plain `erlc` build; the
    // alternative, `rebar3`, would pull `project_plugins` from Hex at build
    // time and make the corpus tier depend on network access it does not
    // otherwise need.
    let sources = sorted_erl_sources(&checkout.join("src"))?;
    let first = checkout.join("src/vararg.erl");
    compile(std::slice::from_ref(&first))?;
    compile(&sources)?;

    match std::fs::rename(&staging, &ebin) {
        Ok(()) => Ok(ebin),
        Err(_) if ebin.join("proper.beam").is_file() => {
            let _ = std::fs::remove_dir_all(&staging);
            Ok(ebin)
        }
        Err(e) => Err(format!(
            "publishing {} as {}: {e}",
            staging.display(),
            ebin.display()
        )),
    }
}

/// What one Common Test run's own `suite.log` said.
struct CtRunLog {
    /// What each case the run reached did, and what it said about it.
    log: SuiteLog,
    /// `None` when the log ends on Common Test's `=elapsed_time` trailer,
    /// meaning the run reached the end of the suite. Otherwise the log's last
    /// lines -- which are both the finding and the evidence for it.
    unfinished_tail: Option<String>,
}

/// Read per-case verdicts out of CT's own `suite.log`.
///
/// CT writes `=case` / `=result` pairs in order; the log is the authority for
/// what actually ran, which matters because a case can disappear (never
/// started) rather than fail.
fn parse_suite_log(logdir: &Path) -> Result<CtRunLog, String> {
    let log =
        find_suite_log(logdir).ok_or_else(|| format!("no suite.log under {}", logdir.display()))?;
    let text =
        std::fs::read_to_string(&log).map_err(|e| format!("reading {}: {e}", log.display()))?;
    let parsed = parse_suite_log_text(&text);
    if parsed.log.verdicts.is_empty() {
        return Err(format!("{} recorded no test cases", log.display()));
    }
    Ok(parsed)
}

/// The whole reading of a `suite.log`, as a pure function of its text.
///
/// Separated from the file handling because every question this module asks of
/// a run -- which cases it reached, which verdict each got, why, and whether it
/// finished -- is answered by the text alone, and a real log is a string a test
/// can hold.
fn parse_suite_log_text(text: &str) -> CtRunLog {
    let mut verdicts = BTreeMap::new();
    let mut reasons = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("=case") {
            // `Module:case` -- keep only the case, the suite is the file.
            let name = rest.trim();
            current = Some(
                name.rsplit_once(':')
                    .map_or(name, |(_, case)| case)
                    .to_owned(),
            );
        } else if let Some(rest) = line.strip_prefix("=result")
            && let Some(case) = current.take()
        {
            // The VERDICT comes from the first line alone. A failure reason is
            // an Erlang term, and one carrying the word `skip` -- a
            // `{skip_reason, ...}` field, a case named `skip_all` -- would turn
            // a recorded failure into a recorded skip if the joined text
            // decided it.
            let verdict = Verdict::parse(rest);
            // Common Test pretty-prints a term reason across several lines, and
            // the continuation carries the part that names the missing thing:
            // `{require_failed,` on the `=result` line and
            // `{not_available,test_host_ipv4_only}}` under it. Stopping at the
            // newline records the shape of the answer and drops the answer.
            // Every other key in the log starts a line with `=`, so that is
            // where the term ends.
            let mut payload = rest.trim().to_owned();
            while let Some(continuation) = lines.peek() {
                if continuation.starts_with('=') {
                    break;
                }
                let continuation = continuation.trim();
                if !continuation.is_empty() {
                    payload.push(' ');
                    payload.push_str(continuation);
                }
                lines.next();
            }
            let key = repeat_key(&verdicts, case);
            reasons.insert(key.clone(), normalise_reason(&payload));
            verdicts.insert(key, verdict);
        }
    }
    CtRunLog {
        log: SuiteLog { verdicts, reasons },
        unfinished_tail: unfinished_tail(text),
    }
}

/// One engine's per-case answer for one suite: what each case did, and what
/// the engine said about it.
///
/// The two travel together because a verdict alone cannot decide agreement.
/// Two engines that both fail a case, for two unrelated reasons, are not
/// agreeing about anything -- and pure verdict equality recorded exactly that
/// as agreement for every symmetric failure in the corpus.
pub(crate) struct SuiteLog {
    /// One verdict per case the run reached.
    verdicts: BTreeMap<String, Verdict>,
    /// The normalised `=result` payload for each case, for the runners that
    /// can say.
    ///
    /// Empty for the ExUnit and package runners: ExUnit's trace line carries no
    /// machine-readable reason, so an absent entry here means "this runner
    /// cannot say", never "there was no reason".
    reasons: BTreeMap<String, String>,
}

impl SuiteLog {
    /// A run whose runner reports no per-case reasons.
    pub(crate) fn verdicts_only(verdicts: BTreeMap<String, Verdict>) -> Self {
        Self {
            verdicts,
            reasons: BTreeMap::new(),
        }
    }

    /// Whether the two engines agree about one case.
    ///
    /// Verdict first, and then -- for a verdict that is not `ok` and that both
    /// runners explained -- the reason. A case both engines passed needs no
    /// reason: `ok` is the whole answer. A case whose verdicts differ is
    /// already divergent. What is left is the symmetric failure and the
    /// symmetric skip, which are exactly the rows a verdict-only comparison
    /// filed as agreement without ever looking at why.
    ///
    /// An absent reason on either side is NOT a difference. The ExUnit and
    /// package runners record none at all, so treating absence as
    /// disagreement would call every Elixir case divergent on the strength of
    /// a harness limitation.
    fn agrees_with(&self, other: &Self, case: &str) -> bool {
        let (mine, theirs) = (self.verdicts.get(case), other.verdicts.get(case));
        if mine != theirs {
            return false;
        }
        if mine == Some(&Verdict::Ok) {
            return true;
        }
        match (self.reasons.get(case), other.reasons.get(case)) {
            (Some(mine), Some(theirs)) => mine == theirs,
            _ => true,
        }
    }
}

/// The cases whose reason a baseline records, and `corpus run` compares.
///
/// Every case this engine did not pass, and no others. A passing case has no
/// reason worth keeping -- `ok` is the whole answer -- and recording one per
/// passing case would add four fifths of the corpus in text nothing reads.
/// What is left is exactly the population a verdict-only comparison could not
/// see into: the failures and the skips, which is where DREAM's remaining gaps
/// live and where a changed reason under an unchanged verdict is a real
/// regression that used to pass `run` silently.
///
/// A case with a verdict but no reason is omitted rather than recorded empty,
/// because the ExUnit and package runners report no reason for ANY case: an
/// empty entry would be indistinguishable from "this engine said nothing", and
/// the comparison treats those two very differently.
fn comparable_reasons(log: &SuiteLog) -> BTreeMap<&String, &String> {
    log.verdicts
        .iter()
        .filter(|(_, verdict)| **verdict != Verdict::Ok)
        .filter_map(|(case, _)| log.reasons.get(case).map(|reason| (case, reason)))
        .collect()
}

/// The key one `=result` line is recorded under, given what the run has
/// already recorded.
///
/// A case name is not unique within a suite. Common Test expands a group
/// wherever `all/0` names it, so a case listed in two groups runs twice and
/// writes two `=case` entries under the one name. Inserting both under that
/// name kept only the LAST, which is not a near miss -- it is the wrong
/// answer, recorded as though it were measured.
///
/// `pg_SUITE` lists seven cases in `cluster` and again in `old_release`, whose
/// `init_per_group` skips the whole group when the previous OTP release is not
/// installed. Seven cases that ran and PASSED were therefore recorded as
/// `skipped` on both engines, which the status page reads as unmeasured: the
/// opposite of what happened, and seven comparisons silently dropped.
/// `interactive_shell_SUITE` does the same to twenty-one cases through its
/// `tty` and `ssh` groups, which run `tty_tests` and `ssh_tests` twice each.
///
/// Numbered by OCCURRENCE, and that is stable across the two engines because
/// both run the same `.beam`: the case list comes from `all/0` and `groups/0`,
/// and Common Test writes a `=case` and a `=result` even for a case it
/// auto-skips because the group's `init_per_group` refused. A run that stopped
/// early WOULD shift the numbering, and such a run is now recorded as an abort
/// rather than compared at all.
///
/// Common Test's own fixtures are excluded and stay collapsed. `init_per_group`
/// runs once per group -- twelve times in `interactive_shell_SUITE` -- and
/// those are the framework setting the suite up rather than the suite measuring
/// anything, so numbering them would add a row per group to every grouped
/// baseline and a divergence row for every group the two engines did not both
/// reach. The cost is that a group fixture that fails in one group and succeeds
/// in a later one is still recorded only by the later; that is unchanged, and
/// the cases it guards carry their own keys regardless.
fn repeat_key(verdicts: &BTreeMap<String, Verdict>, case: String) -> String {
    if !verdicts.contains_key(&case) || is_ct_fixture(&case) {
        return case;
    }
    let mut run = 2;
    while verdicts.contains_key(&format!("{case} #{run}")) {
        run += 1;
    }
    format!("{case} #{run}")
}

/// Whether a case name is one of Common Test's own per-suite, per-group or
/// per-testcase fixtures rather than a test the suite lists in `all/0`.
fn is_ct_fixture(case: &str) -> bool {
    case.starts_with("init_per_") || case.starts_with("end_per_")
}

/// One `=result` payload, reduced to the part that is the ENGINE's answer.
///
/// Two engines that both fail a case can fail it for the same reason or for
/// two unrelated ones, and only the second is a divergence. Comparing the two
/// payloads verbatim cannot tell them apart: a Common Test reason carries pids,
/// refs, the harness's own work directory and the node name the harness chose,
/// none of which are the engine speaking. Byte equality on that text calls
/// every symmetric failure divergent, which is as useless as calling every one
/// of them agreement.
///
/// So the volatile things are replaced by their CLASS, and everything else is
/// kept:
///
/// - Layout whitespace goes. Common Test's `~tkp` wraps a term at a column
///   that depends on how much of the line the reason has already used, so a
///   pid one digit longer moves every line break after it. Runs collapse to one
///   space, and a space touching term punctuation -- which is where a wrap
///   always lands, since `~p` breaks after a comma or an opening bracket --
///   goes entirely.
/// - `<0.123.0>` becomes `<pid>`, `#Ref<...>` `#Ref<>`, `#Port<...>`
///   `#Port<>`, `#Fun<...>` `#Fun<>`. Identities are per-run by construction.
/// - A token holding a `/` becomes `<path>`. The two engines run in separate
///   work directories, under separate Common Test run directories whose names
///   carry both the engine label and a timestamp, so an absolute path differs
///   between them even when the failure is identical. The cost is that a
///   divergence which is ONLY in a path is invisible here; that is the same
///   trade, and it is bounded, because the file names Common Test puts in a
///   stack trace (`{file,"application_SUITE.erl"}`) carry no directory and are
///   left alone.
/// - A `name@host` token becomes `<node>`. The harness gives the two engines
///   deliberately different node names, with the engine label inside.
///
/// Integers are NOT classed. An integer inside a reason term is usually the
/// answer -- an errno, an expected value, the line a stack frame names -- and
/// blanking them would erase exactly the differences this comparison exists to
/// find. Every quantity that genuinely varies per run has distinctive syntax
/// and is handled above by name.
fn normalise_reason(payload: &str) -> String {
    let mut out = String::with_capacity(payload.len());
    let mut token = String::new();
    // A token ends at whitespace or at Erlang term punctuation, so a path or a
    // node name nested inside a tuple is still a token of its own.
    let ends_token = |c: char| c.is_whitespace() || "{}[](),".contains(c);
    let mut chars = payload.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(class) = opaque_class(c, &mut token, &mut chars) {
            flush_token(&mut out, &mut token);
            out.push_str(class);
            continue;
        }
        if !ends_token(c) {
            token.push(c);
            continue;
        }
        flush_token(&mut out, &mut token);
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    flush_token(&mut out, &mut token);
    drop_layout_spaces(out.trim())
}

/// The term punctuation a pretty-printer wraps around.
const TERM_PUNCT: &str = "{}[](),|";

/// Whitespace that only exists because the printer ran out of line, removed.
///
/// A space next to term punctuation is a wrap: `~p` emits none of its own
/// there. A space anywhere else is inside a string or an atom, where it is
/// content and is kept. The cost is that a string holding `", "` is recorded
/// and compared as `","`, which is the same on both engines and so cannot make
/// a difference appear or disappear.
fn drop_layout_spaces(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (at, &c) in chars.iter().enumerate() {
        let wrap = c == ' '
            && (out.chars().last().is_some_and(|c| TERM_PUNCT.contains(c))
                || chars
                    .get(at + 1)
                    .copied()
                    .is_some_and(|c| TERM_PUNCT.contains(c)));
        if !wrap {
            out.push(c);
        }
    }
    out
}

/// The class of an opaque `<...>` identity starting at `c`, consuming it and
/// the tag that introduced it.
///
/// `token` is what has accumulated before the `<`, which is how `#Ref`,
/// `#Port` and `#Fun` are told apart from a bare pid: Common Test writes the
/// tag immediately before the bracket, so a match takes the tag with it.
fn opaque_class(
    c: char,
    token: &mut String,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<&'static str> {
    if c != '<' {
        return None;
    }
    let tagged = matches!(token.as_str(), "#Ref" | "#Port" | "#Fun");
    let class = match token.as_str() {
        "#Ref" => "#Ref<>",
        "#Port" => "#Port<>",
        "#Fun" => "#Fun<>",
        // A bare `<...>` is a pid only when it holds nothing but digits and
        // dots. `<` is also a comparison and the head of `<<...>>`, and a
        // binary's contents are the engine's answer rather than an identity.
        _ => "<pid>",
    };
    let mut body = String::new();
    let mut rest = chars.clone();
    for next in rest.by_ref() {
        if next == '<' {
            return None;
        }
        if next == '>' {
            let numeric = !body.is_empty() && body.chars().all(|c| c.is_ascii_digit() || c == '.');
            if !tagged && !numeric {
                return None;
            }
            *chars = rest;
            if tagged {
                token.clear();
            }
            return Some(class);
        }
        body.push(next);
    }
    None
}

/// How much of a normalised reason a baseline carries per divergence row.
///
/// A Common Test failure reason is `{Error, Stacktrace}` followed by the
/// location, and the stack is mostly `test_server` frames that every case in
/// every suite shares. The first few hundred characters are the error term and
/// the frame that raised it, which is what a person classifying the row needs;
/// the rest is harness plumbing repeated once per row.
///
/// The COMPARISON is over the whole normalised reason, never the excerpt, so
/// nothing is hidden by the cut. Two rows whose excerpts read alike and both
/// end in the elision marker differ somewhere past it, and the run's own
/// `suite.log` is where to look.
const REASON_EXCERPT: usize = 400;

/// One normalised reason, cut to what a baseline row can carry.
fn reason_excerpt(reason: &str) -> String {
    match reason.char_indices().nth(REASON_EXCERPT) {
        None => reason.to_owned(),
        Some((at, _)) => format!("{} ...", &reason[..at]),
    }
}

/// Append one accumulated token, replacing it by its class when it is one of
/// the things the harness varies rather than the engine.
fn flush_token(out: &mut String, token: &mut String) {
    if token.is_empty() {
        return;
    }
    let bare = token.trim_matches(['"', '\'']);
    // Absolute, or multi-segment relative. One slash and no leading one is
    // more often an arity (`lists:foo/1`) than a path, and an arity is the
    // engine's answer.
    let is_path = bare.starts_with('/') || bare.matches('/').count() > 1;
    let is_node = bare.split('@').count() == 2 && bare.split('@').all(|part| !part.is_empty());
    if is_path {
        out.push_str("<path>");
    } else if is_node {
        out.push_str("<node>");
    } else {
        out.push_str(token);
    }
    token.clear();
}

/// Common Test's end-of-run trailer, and the last thing a finished run writes
/// to its `suite.log`.
///
/// `test_server_ctrl:init_tester/10` prints it once `ts_tc/3` returns
/// (`lib/common_test/src/test_server_ctrl.erl`), after `run_test_cases/3` has
/// printed `=finished`, `=failed`, `=successful` and the two skip tallies.
/// Nothing follows it on a run that got that far.
const CT_TRAILER: &str = "=elapsed_time";

/// How much of an unfinished log to carry into the baseline as evidence.
const CT_TAIL_LINES: usize = 12;

/// The log's last lines when it did NOT finish, and `None` when it did.
///
/// POSITION, not presence, and that distinction is the whole gate. The very
/// same `print(major, "=elapsed_time ~w", ...)` runs while the tester is
/// UNWINDING from a crash -- it sits before the `case Result of {'EXIT',...}`
/// arm that reports the crash, so a log that died on its feet carries a
/// trailer with a stacktrace printed after it. Searching the file for the
/// string would call that run finished, which is exactly backwards.
///
/// An empty log is unfinished, not finished: a run that wrote nothing did not
/// reach the end of anything.
fn unfinished_tail(text: &str) -> Option<String> {
    let finished = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.starts_with(CT_TRAILER));
    (!finished).then(|| {
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(CT_TAIL_LINES)..].join("\n")
    })
}

fn find_suite_log(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_suite_log(&path) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|name| name == "suite.log") {
            return Some(path);
        }
    }
    None
}

pub(crate) fn compare_to_baseline(
    root: &Path,
    suite: &SuiteId,
    observed: &SuiteLog,
) -> Result<(), String> {
    let path = suite.baseline_path(root);
    let text = std::fs::read_to_string(&path).map_err(|_| {
        format!(
            "{} is absent; run `cargo xtask corpus regen {suite}` to record it",
            path.display()
        )
    })?;
    let recorded = parse_baseline(&text, suite.name())?;
    let diff = diff_against_baseline(&recorded, observed);

    if diff.is_empty() {
        eprintln!(
            "corpus: {suite} matches the baseline ({} cases, {} of them compared on their reason \
             too)",
            observed.verdicts.len(),
            recorded.reasons.len(),
        );
        return Ok(());
    }
    Err(diff.report(suite))
}

/// Every way a re-run can differ from what a baseline recorded.
///
/// Pure, and separated from the file reading above for the same reason
/// [`render_baseline`] is: this is the judgement `corpus run` exists to make,
/// and it has to be testable without a workspace, a corpus checkout or a
/// toolchain.
#[derive(Default)]
struct BaselineDiff {
    regressed: Vec<String>,
    improved: Vec<String>,
    appeared: Vec<String>,
    vanished: Vec<String>,
    /// Same verdict, new words. The category a verdict-only comparison could
    /// not express, and the one that covers every case both engines fail.
    reworded: Vec<String>,
}

impl BaselineDiff {
    fn is_empty(&self) -> bool {
        self.regressed.is_empty()
            && self.improved.is_empty()
            && self.appeared.is_empty()
            && self.vanished.is_empty()
            && self.reworded.is_empty()
    }

    fn report(&self, suite: &SuiteId) -> String {
        let mut report = format!("corpus: {suite} diverges from its recorded baseline\n");
        for (label, rows) in [
            ("regressed", &self.regressed),
            (
                "newly passing (update the baseline and close the register row)",
                &self.improved,
            ),
            ("not in baseline", &self.appeared),
            ("missing from this run", &self.vanished),
            ("same verdict, different reason", &self.reworded),
        ] {
            if !rows.is_empty() {
                report.push_str(&format!("{label}:\n{}\n", rows.join("\n")));
            }
        }
        report.push_str(
            "re-record with `cargo xtask corpus regen <suite>` once the change is intended.",
        );
        report
    }
}

fn diff_against_baseline(recorded: &RecordedDream, observed: &SuiteLog) -> BaselineDiff {
    let mut diff = BaselineDiff::default();
    for (case, verdict) in &observed.verdicts {
        match recorded.verdicts.get(case) {
            Some(expected) if expected.as_str() == verdict.as_str() => {
                // Same verdict. For a case that did not pass, that is only half
                // the answer: `failed` for a brand new reason is a behaviour
                // change, and comparing verdicts alone reported it as a match.
                if let Some(line) = reason_change(recorded, observed, case) {
                    diff.reworded.push(line);
                }
            }
            Some(expected) => {
                let line = format!(
                    "  {case}: recorded {expected}, observed {}",
                    verdict.as_str()
                );
                if *verdict == Verdict::Ok {
                    diff.improved.push(line);
                } else {
                    diff.regressed.push(line);
                }
            }
            None => diff
                .appeared
                .push(format!("  {case}: {} (not in baseline)", verdict.as_str())),
        }
    }
    diff.vanished = recorded
        .verdicts
        .keys()
        .filter(|case| !observed.verdicts.contains_key(*case))
        .map(|case| format!("  {case}: recorded but did not run"))
        .collect();
    diff
}

/// How one case's reason moved since it was recorded, when it moved at all.
///
/// `None` unless BOTH sides have something to say. A baseline recorded before
/// reasons were kept has none, and the ExUnit and package runners produce none
/// for any case, so treating absence as a difference would fail every such
/// suite on the strength of a harness limitation rather than a behaviour
/// change. This is the same rule [`SuiteLog::agrees_with`] applies when the two
/// engines are compared against each other.
///
/// Both texts are already normalised, so what is left of a difference is the
/// engine speaking: the harness's pids, refs, ports, funs, paths and node names
/// were replaced by their class before either was recorded or observed.
fn reason_change(recorded: &RecordedDream, observed: &SuiteLog, case: &str) -> Option<String> {
    let (was, now) = (recorded.reasons.get(case)?, observed.reasons.get(case)?);
    if was == now {
        return None;
    }
    Some(format!(
        "  {case}:\n    recorded: {}\n    observed: {}",
        reason_excerpt(was),
        reason_excerpt(now)
    ))
}

/// What a committed baseline recorded about DREAM's side of one suite.
struct RecordedDream {
    /// One verdict per case, which is what a re-run is checked against first.
    verdicts: BTreeMap<String, String>,
    /// The normalised reason for the cases that did not pass, where the runner
    /// could say. Empty for a baseline recorded before reasons were kept, and
    /// for every ExUnit and package baseline.
    reasons: BTreeMap<String, String>,
}

/// Recorded DREAM verdicts and reasons for one suite.
fn parse_baseline(text: &str, suite: &str) -> Result<RecordedDream, String> {
    let value: toml::Value = toml::from_str(text).map_err(|e| format!("parsing baseline: {e}"))?;
    let suites = value
        .get("suite")
        .and_then(toml::Value::as_array)
        .ok_or("baseline has no [[suite]] entries")?;
    let entry = suites
        .iter()
        .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(suite))
        .ok_or_else(|| format!("baseline has no entry for {suite}"))?;
    let cases = entry
        .get("dream")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("baseline entry for {suite} has no [suite.dream] table"))?;
    let strings = |table: &toml::map::Map<String, toml::Value>| -> BTreeMap<String, String> {
        table
            .iter()
            .filter_map(|(case, value)| value.as_str().map(|text| (case.clone(), text.to_owned())))
            .collect()
    };
    // Absent on every baseline recorded before reasons were kept, and on every
    // baseline whose runner cannot report one. Absent is not empty: the
    // comparison below skips a case it has no recorded reason for rather than
    // calling the observed one a change.
    //
    // Trimmed because the writer pads: a reason is written as a multi-line
    // basic string opening on its own line, and TOML eats the newline after the
    // opening delimiter but keeps the one before the closing delimiter. That
    // asymmetry is worth a line of code and a paragraph, because it does not
    // fail loudly -- the value merely comes back one newline longer than it
    // went in, so EVERY recorded case would report a changed reason on the
    // first `run` after a re-record, and the gate this table exists to be
    // would be pure noise from the day it landed. A normalised reason has no
    // leading or trailing whitespace of its own (`normalise_reason` trims, and
    // collapses every interior run to one space), so trimming here is exactly
    // the inverse of the padding and cannot erase content.
    let reasons = entry
        .get("dream_reason")
        .and_then(toml::Value::as_table)
        .map(|table| {
            strings(table)
                .into_iter()
                .map(|(case, reason)| (case, reason.trim().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    Ok(RecordedDream {
        verdicts: strings(cases),
        reasons,
    })
}

/// Where a corpus came from: `(repo, tag, commit)`.
///
/// Looked up across BOTH manifests. `otp-matrix.toml` pins the toolchain's own
/// corpora; `ecosystem-matrix.toml` pins the packages, which are a different
/// kind of object with their own release cadence. A baseline that could not
/// name its origin would be unable to detect the pin moving under it, so an
/// unknown corpus is an error rather than an empty stamp.
fn corpus_provenance(root: &Path, corpus: &str) -> Result<(String, String, String), String> {
    let matrix = OtpMatrix::load(root)?;
    if let Some(entry) = matrix.corpora.iter().find(|entry| entry.name == corpus) {
        return Ok((entry.repo.clone(), entry.tag.clone(), entry.commit.clone()));
    }
    let packages = crate::ecosystem::load(root)?;
    if let Some(package) = packages.iter().find(|package| package.name == corpus) {
        return Ok((
            package.repo.clone(),
            package.tag.clone(),
            package.commit.clone(),
        ));
    }
    Err(format!(
        "corpus {corpus:?} is in neither otp-matrix.toml nor ecosystem-matrix.toml"
    ))
}

pub(crate) fn write_baseline(
    root: &Path,
    suite: &SuiteId,
    otp: &SuiteLog,
    dream: &SuiteLog,
    budget: Duration,
    aborts: &[Abort],
) -> Result<(), String> {
    // The suite's OWN project, not always OTP: an Elixir baseline stamped with
    // the OTP commit would survive an Elixir-corpus bump unchanged. Ecosystem
    // packages are pinned in a different manifest entirely, so look there too
    // rather than silently stamping an empty provenance.
    let (corpus_repo, corpus_tag, corpus_commit) = corpus_provenance(root, &suite.corpus)?;
    let matrix = OtpMatrix::load(root)?;
    let provenance = BaselineProvenance {
        corpus_repo,
        corpus_tag,
        corpus_commit,
        otp_version: matrix.erlang,
    };

    let path = suite.baseline_path(root);
    // A suite-level classification, and the classifications on individual
    // divergences, survive a re-record; the verdicts do not. Read once, here,
    // and hand the whole previous file to the renderer.
    let previous = std::fs::read_to_string(&path).ok();
    let body = render_baseline(
        suite,
        &provenance,
        otp,
        dream,
        budget,
        aborts,
        previous.as_deref(),
    );
    let divergences = divergent_cases(otp, dream);
    // Named separately because it is the count a verdict-only comparison used
    // to report as zero: both engines reached the same not-`ok` verdict, and
    // said two different things about why.
    let same_verdict = divergences
        .iter()
        .filter(|case| otp.verdicts.get(**case) == dream.verdicts.get(**case))
        .count();
    let divergent = divergences.len();

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, body).map_err(|e| format!("writing {}: {e}", path.display()))?;
    if aborts.is_empty() {
        eprintln!(
            "corpus: recorded {suite} ({} OTP cases, {} DREAM cases, {divergent} divergent, \
             {same_verdict} of them same-verdict-different-reason)",
            otp.verdicts.len(),
            dream.verdicts.len(),
        );
    } else {
        eprintln!(
            "corpus: recorded {suite} as a PARTIAL record ({}); {} OTP cases and {} DREAM cases \
             survived the abort. It counts for coverage, it does not count as agreement, and \
             `corpus run` will not compare against it.",
            aborts
                .iter()
                .map(|abort| format!("{} {}", engine_label(abort.engine), abort.reason.as_str()))
                .collect::<Vec<_>>()
                .join(", "),
            otp.verdicts.len(),
            dream.verdicts.len(),
        );
    }
    Ok(())
}

/// Where a baseline's corpus came from, resolved once and handed to the
/// renderer so the rendering itself needs no manifests and no filesystem.
struct BaselineProvenance {
    corpus_repo: String,
    corpus_tag: String,
    corpus_commit: String,
    otp_version: String,
}

/// The union of both engines' case names where the two engines disagree.
///
/// The UNION, not just DREAM's. A case OTP runs and DREAM never starts is a
/// divergence -- arguably the most serious kind, because nothing failed and so
/// nothing drew attention. Iterating DREAM's keys alone made those invisible:
/// `base_test.exs` recorded 291 OTP cases against 182 DREAM cases and still
/// reported "0 divergent".
///
/// Disagreement is [`SuiteLog::agrees_with`], not verdict equality. A case both
/// engines FAILED, for two completely unrelated reasons, is not agreement, and
/// counting it as such is how a corpus reports parity it does not have: the
/// committed baselines held 881 same-verdict-not-`ok` cases, every one of them
/// filed as DREAM matching C BEAM without either engine's reason ever being
/// read.
fn divergent_cases<'a>(otp: &'a SuiteLog, dream: &'a SuiteLog) -> Vec<&'a String> {
    otp.verdicts
        .keys()
        .chain(dream.verdicts.keys())
        .collect::<BTreeSet<&String>>()
        .into_iter()
        .filter(|case| !otp.agrees_with(dream, case))
        .collect()
}

/// The whole baseline file, as text.
///
/// Pure on purpose: the format is the contract every other command in this
/// module reads, so it has to be testable without a workspace, a corpus
/// checkout or a toolchain.
#[allow(clippy::too_many_arguments)]
fn render_baseline(
    suite: &SuiteId,
    provenance: &BaselineProvenance,
    otp: &SuiteLog,
    dream: &SuiteLog,
    budget: Duration,
    aborts: &[Abort],
    previous: Option<&str>,
) -> String {
    let BaselineProvenance {
        corpus_repo,
        corpus_tag,
        corpus_commit,
        otp_version,
    } = provenance;

    let mut body = String::new();
    // FIRST, above everything else, when the run did not finish. A reader who
    // opens this file has to learn that it is a partial record before they read
    // a single verdict out of it, and a tool that greps for the marker finds it
    // on line one.
    if !aborts.is_empty() {
        body.push_str(
            "# INCOMPLETE RUN. This file is a PARTIAL RECORD, not a baseline.\n\
             #\n\
             # An engine stopped before it reached the end of this suite. The cases\n\
             # that ran before it stopped are recorded below because they are real\n\
             # measurements and a suite that gets most of the way through is worth\n\
             # more than an empty file -- but the run as a whole measured nothing,\n\
             # so nothing here counts as agreement with C BEAM.\n\
             #\n\
             # `cargo xtask corpus run` refuses to compare against this file, and the\n\
             # generated status page counts every case in it as Unknown. The\n\
             # `[incomplete]` table below says which engine stopped and why, and\n\
             # carries the register classification for the abort itself.\n\
             #\n\
             # A re-record that COMPLETES replaces this file outright, `[incomplete]`\n\
             # table and all.\n\n",
        );
    }
    body.push_str(&format!(
        "# Per-case verdicts for upstream conformance suites.\n\
         #\n\
         # Generated by: cargo xtask corpus regen <suite>\n\
         # Do not hand-edit verdicts. A divergence means DREAM changed; fix DREAM,\n\
         # or re-record deliberately and explain the change.\n\
         #\n\
         # Per case, never per suite: a suite-level tally would let one known\n\
         # divergence hide fifty real ones.\n\
         #\n\
         # Every case where `dream` differs from `otp` needs a classification in\n\
         # [[suite.divergence]] using the parity register's taxonomy. An ADDRESS\n\
         # entry that survives a toolchain bump is a review trigger -- otherwise\n\
         # this file becomes where parity bugs retire.\n\n\
         #\n\
         # `budget_secs` is a hang detector derived from what this suite\n\
         # actually took, not a performance assertion. A run that exceeds it\n\
         # fails as a suite rather than hanging the task.\n\n\
         # PROVENANCE. `corpus` and `suite_path` are the suite's identity and\n\
         # the reason this file sits where it does: a basename is not unique\n\
         # (Elixir repeats thirteen `_test.exs` names across its apps, OTP five\n\
         # `_SUITE.erl` names), so a reader -- and the harness -- needs the\n\
         # project and the in-project path to know which suite this is.\n\n\
         corpus = \"{}\"\nsuite_path = \"{}\"\ncorpus_repo = \"{corpus_repo}\"\n\
         corpus_tag = \"{corpus_tag}\"\ncorpus_commit = \"{corpus_commit}\"\n\
         otp_version = \"{otp_version}\"\nbudget_secs = {}\n",
        suite.corpus,
        suite.path,
        budget.as_secs()
    ));

    // A suite-level classification survives a re-record. It is a structural
    // judgement about the suite -- this whole file is off-target, and here is
    // the boundary that makes it so -- not an observation about a particular
    // run, so regenerating verdicts must not silently drop it and hand the
    // whole suite back to per-case review.
    if let Some((classification, note)) = previous.and_then(suite_classification) {
        body.push_str(&format!(
            "\n# SUITE-LEVEL CLASSIFICATION. This whole suite is off-target for one\n\
             # structural reason, so its divergences are not reviewed case by case.\n\
             suite_classification = \"{classification}\"\n\
             suite_classification_note = \"\"\"\n{}\n\"\"\"\n",
            toml_multiline(&note)
        ));
    }

    // The `[incomplete]` table, between the top-level provenance and the
    // `[[suite]]` verdicts. It has to sit here to be valid TOML at all -- every
    // bare key belongs to the document root until the first table header -- and
    // that is also where a reader wants it: after "which suite is this" and
    // before "what did it do".
    if !aborts.is_empty() {
        // The abort's own register classification, carried forward across
        // repeated failed harvests so a human judgement about WHY the suite
        // cannot run is not re-asked every time. Kept inside `[incomplete]`
        // rather than reusing `suite_classification`, so that a run which
        // finally completes drops the whole table and leaves nothing stale
        // behind.
        let (classification, note) = previous
            .and_then(incomplete_classification)
            .unwrap_or_else(|| ("UNCLASSIFIED".to_owned(), String::new()));
        body.push_str(&format!(
            "\n# Classify the ABORT itself: ADDRESS / DEFERRED / OUT-OF-DOMAIN. A suite\n\
             # DREAM cannot finish is data about the suite, so it is recorded with a\n\
             # classification rather than left out of the corpus.\n\
             [incomplete]\nclassification = \"{classification}\"\nnote = \"\"\"\n{}\n\"\"\"\n",
            toml_multiline(&note)
        ));
        for abort in aborts {
            let recovered = match abort.engine {
                Engine::CBeam => otp.verdicts.len(),
                Engine::Dream => dream.verdicts.len(),
            };
            body.push_str(&format!(
                "\n[[incomplete.abort]]\nengine = \"{}\"\nreason = \"{}\"\n\
                 recovered_cases = {recovered}\ndetail = \"\"\"\n{}\n\"\"\"\n",
                engine_label(abort.engine),
                abort.reason.as_str(),
                toml_multiline(&abort.detail)
            ));
        }
    }
    body.push('\n');
    body.push_str(&format!("[[suite]]\nname = \"{}\"\n\n", suite.name()));

    body.push_str("[suite.otp]\n");
    for (case, verdict) in &otp.verdicts {
        // ExUnit case names carry spaces, slashes and parens
        // ("doctest Atom.to_string/1 (1)"), none of which are valid bare TOML
        // keys, so every key is quoted regardless of project.
        body.push_str(&format!("{} = \"{}\"\n", toml_key(case), verdict.as_str()));
    }
    body.push_str("\n[suite.dream]\n");
    for (case, verdict) in &dream.verdicts {
        body.push_str(&format!("{} = \"{}\"\n", toml_key(case), verdict.as_str()));
    }

    // What DREAM said about every case it did not pass -- the comparison key
    // `corpus run` needs, and the one thing a verdict column cannot carry.
    let recorded_reasons = comparable_reasons(dream);
    if !recorded_reasons.is_empty() {
        body.push_str(
            "\n# What DREAM SAID about each case it did not pass, normalised.\n\
             #\n\
             # `corpus run` re-runs DREAM alone and compares this table as well as the\n\
             # verdicts above, because a case that keeps failing for a NEW reason is a\n\
             # behaviour change wearing an unchanged verdict. Without this the whole\n\
             # symmetric-failure population -- every case both engines fail, which is\n\
             # where DREAM's remaining gaps live -- was outside `run`'s reach.\n\
             #\n\
             # Only cases whose verdict is not `ok`: `ok` is the whole answer, and\n\
             # recording it for a passing case would be noise per passing case.\n\
             #\n\
             # Normalised exactly as the divergence reasons below are, so the key is\n\
             # stable across re-records: pids, refs, ports, funs, paths and node names\n\
             # are their class, everything else is the engine speaking. Recorded WHOLE\n\
             # rather than excerpted, unlike the divergence rows: this text is compared\n\
             # rather than read, so a cut would decide the comparison, and a Common\n\
             # Test reason routinely runs past any excerpt worth reading.\n\
             #\n\
             # Absent for the ExUnit and package runners, which report no machine-\n\
             # readable reason at all. An absent reason is never a difference.\n",
        );
        body.push_str("\n[suite.dream_reason]\n");
        for (case, reason) in recorded_reasons {
            body.push_str(&format!(
                "{} = \"\"\"\n{}\n\"\"\"\n",
                toml_key(case),
                toml_multiline(reason)
            ));
        }
    }

    let divergent = divergent_cases(otp, dream);
    // Carry forward the classification and note for any case that is still
    // divergent. Verdicts are regenerated from the engines, but the taxonomy
    // and the reasoning are the human contribution to this file -- discarding
    // them on every re-record would make the classification discipline
    // unenforceable in practice.
    let retained = previous.map(retained_classifications).unwrap_or_default();

    if !divergent.is_empty() {
        body.push_str(
            "\n# Classify each of these: ADDRESS / DEFERRED / OUT-OF-DOMAIN.\n\
             # `absent` means that engine never ran the case at all.\n\
             #\n\
             # A row whose `otp` and `dream` verdicts READ THE SAME is a case both\n\
             # engines failed, or both skipped, for two different reasons --\n\
             # `otp_reason` and `dream_reason` are the two answers. Same verdict is\n\
             # not agreement: `{undef,...}` where the reference says\n\
             # `{badmatch,{error,timeout}}` is a DREAM gap wearing a matching\n\
             # verdict.\n\
             #\n\
             # Reasons are normalised before they are compared and recorded: pids,\n\
             # refs, ports, funs, filesystem paths and node names are replaced by\n\
             # their class, because the harness varies those between the two runs by\n\
             # construction. Everything else is the engine speaking and is kept. A\n\
             # reason ending in ` ...` is cut for length; the comparison used the\n\
             # whole text.\n",
        );
        // A partial record's divergences are not a review queue: half of them
        // are "the engine that was killed never reached this case", which no
        // classification can make true or false. The `[incomplete]` table takes
        // the suite out of per-case review for exactly that reason. They are
        // still written, because the recovered prefix is a real measurement and
        // because a classification a human already made must survive a harvest
        // that happened to abort.
        if !aborts.is_empty() {
            body.push_str(
                "# This run did not finish, so these are not a review queue: see\n\
                 # `[incomplete]` above.\n",
            );
        }
        for case in &divergent {
            let (classification, note) = retained
                .get(*case)
                .cloned()
                .unwrap_or_else(|| ("UNCLASSIFIED".to_owned(), String::new()));
            body.push_str(&format!(
                "\n[[suite.divergence]]\ncase = {}\notp = \"{}\"\ndream = \"{}\"\n",
                toml_key(case),
                otp.verdicts.get(*case).map_or("absent", |v| v.as_str()),
                dream.verdicts.get(*case).map_or("absent", |v| v.as_str()),
            ));
            // The two engines' own words, for the rows where the verdicts alone
            // say nothing -- `otp = "failed"` beside `dream = "failed"` is
            // otherwise a divergence with no visible difference in it. Written
            // whenever a reason exists, including on a row whose verdicts do
            // differ, because "why" is what a classification is made of.
            for (field, log) in [("otp_reason", otp), ("dream_reason", dream)] {
                if let Some(reason) = log.reasons.get(*case) {
                    body.push_str(&format!(
                        "{field} = \"\"\"\n{}\n\"\"\"\n",
                        toml_multiline(&reason_excerpt(reason))
                    ));
                }
            }
            body.push_str(&format!(
                "classification = \"{classification}\"\nnote = \"\"\"\n{}\n\"\"\"\n",
                toml_multiline(&note),
            ));
        }
    }
    body
}

/// What a baseline records about a run that did not finish.
///
/// The presence of this is the single fact everything downstream keys on: the
/// file is a partial record rather than a baseline. `corpus run` will not
/// compare against it, the status page counts its cases as Unknown rather than
/// as agreement, and `check-corpus-classification` asks for the abort to be
/// classified instead of asking for its divergences to be.
struct IncompleteRecord {
    classification: String,
    note: String,
    /// One row per engine that stopped: engine label, reason, cases recovered.
    aborts: Vec<(String, String, usize)>,
}

impl IncompleteRecord {
    /// A one-line rendering for a terminal: which engine stopped, and why.
    fn summary(&self) -> String {
        self.aborts
            .iter()
            .map(|(engine, reason, recovered)| {
                format!("{engine} {reason} after {recovered} case(s)")
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// The `[incomplete]` table of a baseline, if it has one.
fn incomplete_record(text: &str) -> Option<IncompleteRecord> {
    let value = toml::from_str::<toml::Value>(text).ok()?;
    let table = value.get("incomplete")?;
    let field = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let aborts = table
        .get("abort")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|abort| {
                    let text = |key: &str| {
                        abort
                            .get(key)
                            .and_then(toml::Value::as_str)
                            .unwrap_or("unknown")
                            .to_owned()
                    };
                    let recovered = abort
                        .get("recovered_cases")
                        .and_then(toml::Value::as_integer)
                        .unwrap_or_default();
                    (
                        text("engine"),
                        text("reason"),
                        recovered.unsigned_abs() as usize,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Some(IncompleteRecord {
        classification: field("classification"),
        note: field("note"),
        aborts,
    })
}

/// The abort's own classification and note, for carry-forward across repeated
/// failed harvests.
fn incomplete_classification(text: &str) -> Option<(String, String)> {
    let record = incomplete_record(text)?;
    (!record.classification.is_empty()).then_some((record.classification, record.note))
}

/// A one-line description of a committed PARTIAL record, or `None` when the
/// suite's baseline is a real one (or absent).
fn partial_record_summary(root: &Path, suite: &SuiteId) -> Result<Option<String>, String> {
    let path = suite.baseline_path(root);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    // Parsed rather than grepped: a comment banner is for people, and a tool
    // that decided this on a substring would be fooled by a classification note
    // that quotes one.
    toml::from_str::<toml::Value>(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    Ok(incomplete_record(&text).map(|record| record.summary()))
}

/// Existing `case -> (classification, note)` pairs from a baseline file.
fn retained_classifications(text: &str) -> BTreeMap<String, (String, String)> {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return BTreeMap::new();
    };
    let Some(entries) = value
        .get("suite")
        .and_then(toml::Value::as_array)
        .and_then(|suites| suites.first())
        .and_then(|entry| entry.get("divergence"))
        .and_then(toml::Value::as_array)
    else {
        return BTreeMap::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let case = entry.get("case")?.as_str()?.to_owned();
            let classification = entry.get("classification")?.as_str()?.to_owned();
            let note = entry
                .get("note")
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            Some((case, (classification, note)))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn engine_label(engine: Engine) -> &'static str {
    match engine {
        Engine::CBeam => "cbeam",
        Engine::Dream => "dream",
    }
}

pub(crate) fn dream_binary(root: &Path) -> Result<PathBuf, String> {
    let target = crate::target_dir(root);
    for profile in ["release", "debug"] {
        let candidate = target.join(profile).join("dreamvm");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "no dreamvm binary under {}/{{release,debug}}; build it first",
        target.display()
    ))
}

/// A private tmux socket directory for one suite run, kept SHORT on purpose.
///
/// A tmux socket is a UNIX domain socket, so its whole path has to fit in
/// `sockaddr_un.sun_path`: 108 bytes on Linux, and tmux appends
/// `/tmux-<uid>/default` to whatever `TMUX_TMPDIR` names. A corpus work
/// directory is nowhere near short enough once the corpus, suite and engine are
/// all in the path, and an over-long socket fails with "File name too long"
/// rather than anything a suite reports usefully: `start_tmux/1` would then
/// badmatch its `"" = tmux("-u new-session ...")` and skip the suite. That
/// trades one silent failure for another, which is the outcome the `Unknown`
/// column exists to prevent.
///
/// Keyed by process id so two suites running in parallel cannot kill each
/// other's sessions with the same untargeted `kill-session` that made this
/// function necessary.
fn private_tmux_tmpdir() -> Result<PathBuf, String> {
    let dir = dirs_next_home()
        .join(".cache")
        .join("dvm-tmux")
        .join(std::process::id().to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The home directory, without taking a dependency for one lookup.
fn dirs_next_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Copy the suite, its `_data` directory, its headers, and the transitive
/// closure of the sibling modules it references.
///
/// Headers are copied unconditionally. They are consumed only by `-include`,
/// so an unused one costs nothing, where a *missing* one fails `erlc` before
/// Common Test ever starts — `kernel_test_lib.erl` includes
/// `kernel_test_lib.hrl`, which is why no `lib/kernel/test` suite could run.
///
/// Modules are resolved by a transitive identifier scan rather than by a naming
/// convention. The previous `_lib`-suffix rule was fitted to `lists_SUITE`'s
/// `error_info_lib` and misses the helpers most suites actually use
/// (`erts_test_utils`, `trace_sessions`, `socket_test_evaluator`, `binref`,
/// `random_iolist`). A plain identifier scan rather than a `mod:fun` call
/// pattern, because several helpers are reached through a macro — `?SEV:foo()`
/// where a header carries `-define(SEV, socket_test_evaluator)` — so the module
/// name appears as a bare token and never before a colon.
///
/// `helper_dirs` are the manifest's other corpus paths, because upstream shares
/// some helpers across applications: `lib/stdlib/test/io_proto_SUITE` calls
/// `rtnode` and `io_ansi_SUITE` calls `shell_test_lib`, both of which live in
/// `lib/kernel/test`. A suite that never receives such a helper fails in
/// `init_per_suite` on BOTH engines, which records no divergence and reads on
/// the status page as silence rather than as a gap.
///
/// Resolution there is deliberately narrower than the sibling scan: only a
/// qualified `module:function` reference in code counts, per
/// [`qualified_modules`]. A plain identifier scan is safe inside one directory
/// and is not safe across five: `ts`, `dummy`, `cleanup` and `ch` are all
/// ordinary atoms in suite prose and all name a helper module somewhere in the
/// corpus, and `ts.erl` would in turn drag in the whole `ts_*` family — which
/// changes what `ts_install_cth` does at runtime for every suite in the corpus.
/// Measured against the pinned commit, the qualified rule resolves four helpers
/// across eight suites and nothing else.
///
/// Returns the source of every shared helper copied from another application,
/// because what such a helper does decides part of the suite's own setup: see
/// [`suite_needs_distribution`].
/// The module a source file declares, if it declares one plainly.
///
/// Used to spot a helper whose declaration disagrees with its file name, which
/// upstream ships deliberately as a fixture rather than by mistake. Only a
/// plain `-module(name).` counts: a parameterised or macro-built declaration is
/// not something to guess at, and returning `None` there keeps the caller on
/// its normal path.
fn declared_module(source: &Path) -> Option<String> {
    let text = std::fs::read_to_string(source).ok()?;
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("-module("))
        .and_then(|rest| rest.split(')').next())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

fn copy_suite_inputs(
    suite_dir: &Path,
    helper_dirs: &[PathBuf],
    suite: &str,
    work: &Path,
    property_tests: bool,
) -> Result<Vec<String>, String> {
    let suite_source = suite_dir.join(format!("{suite}.erl"));
    copy_into(&suite_source, work)?;
    let data = suite_dir.join(format!("{suite}_data"));
    if data.is_dir() {
        copy_tree(&data, &work.join(format!("{suite}_data")))?;
    }
    // `ct_property_test:init_per_suite/1` derives the property directory from
    // `data_dir`'s PARENT, so it must sit beside the suite in the work tree
    // under that exact name. It is copied whole rather than per suite: the
    // tool compiles every `.erl` it finds there with `make:all/1`, which is
    // upstream's own arrangement, and a partial copy would be a different
    // input from the one OTP tests against.
    let property_test = suite_dir.join("property_test");
    if property_tests && property_test.is_dir() {
        copy_tree(&property_test, &work.join("property_test"))?;
    }

    let mut siblings: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut texts: Vec<String> = vec![read_source(&suite_source)?];
    for entry in std::fs::read_dir(suite_dir)
        .map_err(|e| format!("reading {}: {e}", suite_dir.display()))?
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("hrl") => {
                copy_into(&path, work)?;
                texts.push(read_source(&path)?);
            }
            // Other suites are excluded: a suite naming another in a comment
            // would otherwise drag in an unrelated compile.
            Some("erl") if stem != suite && !stem.ends_with("_SUITE") => {
                siblings.insert(stem.to_owned(), path);
            }
            _ => {}
        }
    }

    // Helpers upstream shares across applications. Keyed by module name, first
    // manifest path wins, and a name the suite's own directory already supplies
    // never reaches here -- `random_iolist` and `ignore_cores` each exist in two
    // corpus paths, and the copy beside the suite is the one it was written
    // against.
    let mut shared: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in helper_dirs {
        for entry in std::fs::read_dir(dir)
            .map_err(|e| format!("reading {}: {e}", dir.display()))?
            .filter_map(Result::ok)
        {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("erl")
                || stem == suite
                || stem.ends_with("_SUITE")
                || siblings.contains_key(stem)
            {
                continue;
            }
            shared.entry(stem.to_owned()).or_insert(path);
        }
    }

    let mut shared_sources: Vec<String> = Vec::new();
    let mut copied: BTreeSet<String> = BTreeSet::new();
    while let Some(text) = texts.pop() {
        for ident in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            let Some(path) = siblings.get(ident) else {
                continue;
            };
            if copied.insert(ident.to_owned()) {
                copy_into(path, work)?;
                texts.push(read_source(path)?);
            }
        }
        for module in qualified_modules(&text) {
            let Some(path) = shared.get(&module) else {
                continue;
            };
            if !copied.insert(module) {
                continue;
            }
            copy_into(path, work)?;
            let helper = read_source(path)?;
            shared_sources.push(helper.clone());
            // A shared helper's own headers come with it. Only the ones it
            // includes: the directory it lives in belongs to another
            // application's suites, and copying every header there would put
            // names in the work tree that this suite never asked for.
            // `shell_test_lib` includes `shell_test_lib.hrl`, and without it
            // `erlc` fails before Common Test starts.
            let dir = path.parent().unwrap_or(suite_dir);
            for header in included_headers(&helper) {
                let header = dir.join(header);
                if header.is_file() {
                    copy_into(&header, work)?;
                    texts.push(read_source(&header)?);
                }
            }
            texts.push(helper);
        }
    }
    Ok(shared_sources)
}

/// The module names `text` references as a qualified call, `module:function`.
///
/// Comments and literals are removed first, because the bare-token scan this
/// backstops is only defensible within one directory. `ct:log("~ts: ~s", ...)`
/// in `rtnode` puts `ts` immediately before a colon inside a format string, and
/// resolving that would pull `lib/common_test/test_server/ts.erl` and its whole
/// `ts_*` closure into a suite that references none of it.
///
/// `::` and `:=` are excluded: a type annotation and a map update are not
/// calls, and both put a lowercase name immediately before a colon.
fn qualified_modules(text: &str) -> BTreeSet<String> {
    let code = strip_comments_and_literals(text);
    let bytes = code.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'@';
    let mut modules = BTreeSet::new();
    let mut at = 0;
    while at < bytes.len() {
        if !ident(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && ident(bytes[at]) {
            at += 1;
        }
        // An unquoted atom, which is what a module name in a call is.
        if !bytes[start].is_ascii_lowercase() || bytes.get(at) != Some(&b':') {
            continue;
        }
        if matches!(bytes.get(at + 1), Some(b':' | b'=')) {
            continue;
        }
        modules.insert(code[start..at].to_owned());
    }
    modules
}

/// Erlang source with `%` comments, strings, quoted atoms and character
/// literals replaced by whitespace, so a scan sees code and not prose.
fn strip_comments_and_literals(text: &str) -> String {
    let mut code = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        code.push('\n');
                        break;
                    }
                }
            }
            '"' | '\'' => {
                while let Some(inner) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                    } else if inner == c {
                        break;
                    }
                }
                code.push(' ');
            }
            // A character literal: `$a`, `$\n`, and `$"` -- which would
            // otherwise open a string that swallows the rest of the file.
            '$' => {
                if let Some('\\') = chars.clone().next() {
                    chars.next();
                }
                chars.next();
                code.push(' ');
            }
            _ => code.push(c),
        }
    }
    code
}

/// The file names an Erlang source includes with `-include("...")`.
///
/// `-include_lib` is deliberately not resolved: it names an application on the
/// code path, which the pinned OTP already supplies.
fn included_headers(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix("-include(\"")?;
            let name = rest.split('"').next()?;
            // Upstream writes a bare name, but a path would escape the work
            // tree, so only the file name is honoured.
            Path::new(name)
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .collect()
}

/// Read a corpus source file. Upstream suites are not all UTF-8 clean, and a
/// helper that fails to decode must not take the whole run down.
fn read_source(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|e| format!("reading {}: {e}", path.display()))
}

fn copy_into(file: &Path, dir: &Path) -> Result<(), String> {
    let name = file.file_name().ok_or("unnamed source file")?;
    std::fs::copy(file, dir.join(name)).map_err(|e| format!("copying {}: {e}", file.display()))?;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("creating {}: {e}", to.display()))?;
    for entry in std::fs::read_dir(from)
        .map_err(|e| format!("reading {}: {e}", from.display()))?
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)
                .map_err(|e| format!("copying {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn sorted_erl_sources(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut sources: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("reading {}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "erl"))
        .collect();
    // Helper modules first: a suite's `-include` and call sites resolve
    // against what is already compiled in the output directory.
    sources.sort_by_key(|path| {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        (!stem.ends_with("_lib") && !stem.starts_with("ts_"), stem)
    });
    Ok(sources)
}

/// Compile-free driver: the suite `.beam` files are already built beside it.
/// The escript that drives one suite under Common Test.
///
/// It starts distribution before running the suite. Most OTP suites reach for
/// a peer node -- `?CT_PEER()` expands to `test_server:start_peer/3`, which
/// always supplies a `name`, and `peer:start_link/1` raises `error(not_alive)`
/// unless the origin is distributed. Without this the entire `lib/kernel/test`
/// tier, plus `socket_SUITE`, `gen_tcp_misc_SUITE`, `erl_distribution_SUITE`,
/// `global_SUITE` and `seq_trace_SUITE`, cannot run at all.
///
/// A bare `escript` cannot take `-sname` on its command line, so the node is
/// started from inside `main/1`. The cookie is set explicitly rather than
/// inherited: `peer` passes on only the `args` it is given, and
/// `test_server:start_peer` injects `-setcookie erlang:get_cookie()`, so the
/// origin's cookie has to be a real value both sides agree on.
///
/// It arrives in `ERL_FLAGS`, and `main/1` clears that variable before running
/// anything, so the value reaches this node once and no child node twice. See
/// the comment there: two `-setcookie` flags are worth less than one.
///
/// Distribution failing is NOT fatal: a suite that never starts a peer still
/// runs, and reporting the whole suite as an error would lose that coverage.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir, Suite, LogDir, NodeName, Cookie, PropertyTool]) ->
    code:add_patha(Dir),
    add_property_tool(PropertyTool),
    ok = filelib:ensure_dir(filename:join(LogDir, "x")),
    %% The emulator has already consumed ERL_FLAGS by the time main/1 runs, so
    %% clearing it costs this node nothing and keeps CHILD nodes from
    %% inheriting a second `-setcookie`. `peer` puts one in the child's argv;
    %% the inherited environment supplied another, and OTP's
    %% auth:init_setcookie/3 treats any two arity-1 occurrences as none at all
    %% and falls back to $HOME/.erlang.cookie. Every ?CT_PEER() peer therefore
    %% authenticated with the developer's home cookie against an origin using
    %% the corpus cookie, and the connection was rejected -- which made
    %% suites like ref_SUITE:external_size fail on the ORACLE side, for a
    %% harness reason, and turned the comparison upside down.
    os:unsetenv("ERL_FLAGS"),
    start_distribution(NodeName, Cookie),
    R = ct:run_test([{suite, filename:join(Dir, Suite)},
                     {logdir, LogDir}, {auto_compile, false}]),
    io:format("ct_result|~s|~0p~n", [completeness(R), R]),
    %% A BOUNDED halt, and the mirror image of the completeness check above.
    %% That one stops an UNFINISHED run being recorded as complete; this one
    %% stops a FINISHED run being thrown away.
    %%
    %% `halt/1` flushes with `flush_timeout` defaulting to `infinity`
    %% (`erts/preloaded/src/erlang.erl`), so a suite that leaves one port unable
    %% to close hangs here AFTER it has already said everything it has to say.
    %% `gen_tcp_misc_SUITE` did exactly that on the ORACLE side: it printed
    %% `ct_result|{85,0,{4,0}}` and then sat in the flush until the harness
    %% killed it at the run ceiling. The kill is a timeout abort, so a completed
    %% 89-case run was recorded as a partial -- for both engines, because a
    %% suite needs both columns.
    %%
    %% 30 s is a flush bound, not a run bound: everything the suite produces is
    %% already on stdout and in `suite.log` by the time this line is reached.
    erlang:halt(0, [{flush_timeout, 30000}]).

%% Did ct:run_test/1 return a run that FINISHED?
%%
%% Decided here, in Erlang, rather than by re-reading the `~p` rendering on the
%% Rust side: the documented success shape is `{Ok, Failed, {UserSkipped,
%% AutoSkipped}}` and everything else -- `{error, Reason}`, a bare `killed`
%% when Common Test's own controller is taken out from under the run, a
%% TestRunnerPid -- is a run that did not. Pattern matching answers that
%% exactly; a substring test on formatted output guesses at it.
%%
%% The raw term is printed either way, because "what did it say instead" is the
%% first thing a person reading a partial record wants to know. `~0p` rather
%% than `~p`: a crash term carries a stacktrace, and pretty-printing wraps it
%% across lines where only the first one still starts with the sentinel.
completeness({Ok, Failed, {UserSkipped, AutoSkipped}})
  when is_integer(Ok), is_integer(Failed),
       is_integer(UserSkipped), is_integer(AutoSkipped) ->
    "complete";
completeness(_Other) ->
    "incomplete".

add_property_tool("-") ->
    %% This suite does not call ct_property_test, so no tool is needed.
    ok;
add_property_tool(Ebin) ->
    %% `ct_property_test:init_tool/1` looks the tool up by calling
    %% `proper:module_info()`, and the property modules resolve
    %% `-include_lib("proper/include/proper.hrl")` through `code:lib_dir/1`.
    %% Both are satisfied by one path entry, because the cached checkout is
    %% named `proper-<commit>` -- which is the `<app>-<vsn>` shape `code`
    %% already understands.
    true = code:add_patha(Ebin),
    ok.

start_distribution("-", _Cookie) ->
    %% This suite never reaches for a peer, so it runs non-distributed.
    ok;
start_distribution(NodeName, _Cookie) ->
    %% The cookie arrives as `-setcookie` in ERL_FLAGS, so it is already in
    %% place when the VM starts -- exactly how a real launcher supplies it.
    %% It cannot be set from here: erlang:set_cookie/1 goes through
    %% auth:set_cookie/1, which raises `distribution_not_started` before
    %% net_kernel is up, and setting it AFTER hits the open parity row "a
    %% cookie changed after boot does not reach the inbound handshake" --
    %% which this harness reproduced as `bad cookie` at challenge_reply.
    case net_kernel:start([list_to_atom(NodeName), shortnames]) of
        {ok, _} ->
            io:format("corpus_node|~p~n", [node()]);
        {error, Reason} ->
            %% Report and continue: suites that need a peer will fail on their
            %% own terms, which is a per-case verdict rather than a lost suite.
            io:format("corpus_node_failed|~p~n", [Reason])
    end.
"#;

// ---------------------------------------------------------------------------
// Elixir (ExUnit)
// ---------------------------------------------------------------------------

/// Run one upstream Elixir test file and collect per-test verdicts.
///
/// ExUnit's default output is a row of dots, which is a suite-level tally and
/// exactly what this tier refuses to record. `ExUnit.configure(trace: true)`
/// switches it to one line per test with the test's own name, which is what
/// makes a per-case baseline possible. The helper calls `ExUnit.start/0`
/// itself, so the configure has to land between requiring the helper and
/// requiring the test file.
fn run_elixir_suite(
    root: &Path,
    suite: &SuiteId,
    engine: Engine,
    budget: Duration,
) -> Result<RunOutcome, String> {
    let matrix = OtpMatrix::load(root)?;
    let corpus_entry = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == "elixir")
        .ok_or("otp-matrix.toml has no [canonical.corpus.elixir]")?;
    let corpus = crate::upstream_corpus::materialize(root, corpus_entry)?;

    // The suite's path is part of its identity, so there is nothing to search
    // for. Searching by basename is what let two different `supervisor_test.exs`
    // files -- one under `lib/elixir/test`, one under `lib/ex_unit/test` --
    // resolve to whichever sorted first and share a single baseline.
    let absolute = corpus.join(&suite.path);
    if !absolute.is_file() {
        return Err(format!(
            "{} is not in the materialized Elixir corpus",
            suite.path
        ));
    }
    // Each test root has its own `test_helper.exs`, and ExUnit resolves fixture
    // and scratch paths relative to the project the helper belongs to, so the
    // working directory is the app that owns the file rather than `lib/elixir`.
    let (cwd, relative) = split_at_test_root(&corpus, &absolute).ok_or_else(|| {
        format!(
            "{} is not under a recognisable Elixir test root",
            absolute.display()
        )
    })?;

    // Every Elixir app roots its helper at `test/test_helper.exs`, except
    // `lib/elixir`, which keeps it beside the suites in `test/elixir/`.
    let helper_relative = ["test/test_helper.exs", "test/elixir/test_helper.exs"]
        .into_iter()
        .find(|candidate| cwd.join(candidate).is_file())
        .ok_or_else(|| format!("no test_helper.exs under {}", cwd.display()))?
        .to_owned();

    let mut command = match engine {
        Engine::CBeam => {
            let elixir = dreamvm_test_toolchain::ElixirInstallation::discover()
                .map_err(|e| e.to_string())?;
            Command::new(elixir.executable("elixir").map_err(|e| e.to_string())?)
        }
        Engine::Dream => {
            let mut c = Command::new(dream_binary(root)?);
            c.arg("elixir");
            c
        }
    };
    command
        // The helper belonging to THIS app, not `lib/elixir`'s: ex_unit and
        // mix each ship their own, and loading the wrong one leaves the suite
        // without the fixtures and configuration it expects.
        .args(["-r", &helper_relative])
        .args(["-e", "ExUnit.configure(trace: true)"])
        .args(["-r", &relative])
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        // Same tmux isolation the Erlang runner takes, for the same reason: an
        // upstream suite that shells out to tmux must not be able to reach the
        // developer's server. Applied here too rather than only where a suite
        // is known to need it, because the protection is worthless if it has to
        // be remembered per corpus.
        .env("TMUX_TMPDIR", private_tmux_tmpdir()?)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .current_dir(&cwd);
    // A killed child's captured output is kept, not discarded: ExUnit's trace
    // is written line by line as tests finish, so the output of a run that was
    // stopped is the prefix that did run. That is the same recovery the Common
    // Test runner gets from a partially-written `suite.log`.
    //
    // A NON-ZERO exit is deliberately not an abort here. ExUnit exits non-zero
    // whenever any test fails, which is the ordinary case this tier exists to
    // record.
    let (text, aborted) = match crate::run_command_bounded(&mut command, budget) {
        Ok(output) => (
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            None,
        ),
        Err(error) => (
            error.captured_output(),
            Some(Abort::from_bounded(engine, &error)),
        ),
    };
    let verdicts = parse_exunit_trace(&text);
    if verdicts.is_empty() && aborted.is_none() && !exunit_reported_zero_tests(&text) {
        return Err(format!(
            "{suite} under {} produced no per-test lines:\n{text}",
            engine_label(engine)
        ));
    }
    Ok((SuiteLog::verdicts_only(verdicts), aborted))
}

/// Whether an ExUnit run completed and reported zero tests.
///
/// A run with no per-test lines is ambiguous on its face: the file may
/// genuinely contain no tests, or the engine may have died before printing
/// anything. Those want opposite treatment, so the distinction is taken from
/// ExUnit's own summary rather than inferred from the absence of output.
/// `changelog_test.exs` is the real case: its whole body doctests a markdown
/// file outside the test tree, so against this corpus it defines nothing.
///
/// Recording it matters more than the one file. A suite that legitimately
/// defines no cases is a MEASUREMENT, and keeping it turns a later change into
/// a visible diff: if that markdown arrives and the oracle starts producing
/// thirty tests, the re-record says so instead of the suite quietly appearing.
fn exunit_reported_zero_tests(text: &str) -> bool {
    text.lines().any(|line| {
        let plain: String = strip_ansi(line);
        let plain = plain.trim();
        plain == "Result: 0 tests" || plain.starts_with("0 tests,") || plain.contains(" 0 tests, ")
    })
}

/// Extract per-test verdicts from ExUnit's trace output.
///
/// A completed test prints `* <name> (<time>ms)`; a failure is additionally
/// listed as `N) <name> (<Module>)` in the failure section. Recording the
/// failure section last lets it overwrite the completion line, so a test that
/// ran and then failed is `failed` rather than `ok`.
pub(crate) fn parse_exunit_trace(text: &str) -> BTreeMap<String, Verdict> {
    let plain = strip_ansi(text);
    let mut verdicts = BTreeMap::new();
    for line in plain.lines() {
        let trimmed = line.trim();
        // A completed line interleaves the start and finish markers and ends
        // with the source location, e.g.
        //   * test to_string/1 [L#12]  * test to_string/1 (0.00ms) [L#12]
        // so the name is what sits between the LAST `* ` and the timing --
        // not the end of the line.
        if let Some(marker) = trimmed.rfind("* ") {
            let rest = &trimmed[marker + 2..];
            if let Some(ms) = rest.find("ms)")
                && let Some(open) = rest[..ms].rfind(" (")
            {
                verdicts.insert(rest[..open].trim().to_owned(), Verdict::Ok);
            }
        }
    }
    for line in plain.lines() {
        let trimmed = line.trim();
        let Some((index, rest)) = trimmed.split_once(") ") else {
            continue;
        };
        if index.chars().all(|c| c.is_ascii_digit()) && !index.is_empty() {
            let name = rest.rsplit_once(" (").map_or(rest, |(name, _)| name);
            verdicts.insert(name.trim().to_owned(), Verdict::Failed);
        }
    }
    verdicts
}

/// ExUnit colourises its output; the verdict parser wants plain text.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Generated status documents
// ---------------------------------------------------------------------------

/// Where the generated per-corpus status pages live.
///
/// A directory of their own, and named for the corpus alone inside it. There
/// is one page per corpus and the set grows with every project the tier
/// admits, so flat `corpus-status-<project>.md` files spend most of their name
/// restating what they have in common and crowd out the hand-written reference
/// pages they sit beside. The path carries the shared part exactly once.
///
/// `conformance/` rather than `ecosystem/`: these pages cover the TOOLCHAIN
/// corpora (OTP, Elixir) as well as ecosystem packages, and the two are
/// deliberately different objects -- `otp-matrix.toml` pins the toolchain's
/// own suites to one version because they are the same artifact, while
/// `ecosystem-matrix.toml` tracks packages whose published contract is a
/// *range* of releases. Naming the directory for one of them would blur a
/// distinction the manifests keep on purpose. The tier's own name covers both.
const STATUS_DIR: &str = "docs/reference/conformance";

/// One suite's contribution to a status page.
struct SuiteStatus {
    name: String,
    /// The suite's path inside its corpus -- printed alongside the name so a
    /// repeated basename is still identifiable on the page.
    path: String,
    cases: usize,
    agreeing: usize,
    /// Cases the ORACLE skipped, so DREAM's behaviour there is unknown.
    ///
    /// The upstream engine is the reference. When it skips a case there is no
    /// reference verdict, so whatever DREAM did cannot be judged right or
    /// wrong -- not agreement, not divergence, simply unmeasured. Keyed on the
    /// oracle alone rather than on both engines skipping, because a case the
    /// oracle skipped is unknowable even when DREAM ran it and produced a
    /// confident-looking answer.
    ///
    /// This exists because folding these into the agreement count let a suite
    /// that measured nothing report as perfect: `lists_property_test_SUITE`
    /// read "109 cases, 109 agreeing, 0 divergent" while skipping all 109 for
    /// want of an installed property-testing tool. The tier's own principle is
    /// that a symmetric skip costs nothing *only when the symmetry is
    /// genuinely environmental*; when it comes from setup the harness does not
    /// perform, it turns real coverage into silence.
    unknown: usize,
    divergences: Vec<(String, String, String)>,
    /// `Some` when the recorded run did not finish.
    ///
    /// A partial record cannot report agreement for the same reason a skipped
    /// case cannot: nothing was measured end to end, so there is no result to
    /// stand behind. Every case it recovered is counted as Unknown, and the page
    /// names the suite in its own section rather than letting a truncated run
    /// sit in the table looking like a small one.
    incomplete: Option<IncompleteRecord>,
}

/// `cargo xtask corpus status [--check]` -- regenerate the per-language status
/// pages from the committed baselines.
///
/// Generated rather than hand-maintained. A status document written by hand
/// rots within two toolchain bumps, and this project's own pitfall list names
/// that failure mode; the baselines already carry the verdicts and the
/// classifications the page needs, so the page is a projection of data that has
/// to be correct anyway.
///
/// `--check` regenerates into memory and fails on any difference, which is what
/// the integrity tier runs: a stale page is then a gate failure rather than
/// something a reader has to notice.
pub(crate) fn cmd_corpus_status(check: bool, only: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    // Coverage belongs on the page, not only behind a command. The count of
    // suites WITHOUT a baseline is the number most easily lost track of, and a
    // page that reports only what has been run overstates what is known.
    let candidates = candidate_suites(&root).unwrap_or_default();
    let mut by_project: BTreeMap<String, Vec<SuiteStatus>> = BTreeMap::new();
    for suite in baselined_suites(&root)? {
        let status = read_suite_status(&root, &suite)?;
        by_project
            .entry(suite.corpus.clone())
            .or_default()
            .push(status);
    }

    let mut stale = Vec::new();
    let mut matched = false;
    for (project, mut suites) in by_project {
        // `--check` deliberately ignores the filter: the integrity tier asks
        // whether ANY page has drifted, and a narrowed check that passes says
        // nothing about the pages it skipped.
        if !check && only.is_some_and(|wanted| wanted != project) {
            continue;
        }
        matched = true;
        suites.sort_by(|a, b| a.path.cmp(&b.path));
        let available = candidates.get(&project).map_or(0, Vec::len);
        let rendered = render_status(&project, &suites, available);
        let path = root.join(STATUS_DIR).join(format!("{project}.md"));
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current == rendered {
            continue;
        }
        if check {
            stale.push(path.display().to_string());
        } else {
            // A new corpus's first page lands in a directory that may not
            // exist yet -- the tier admits projects by manifest entry, and
            // nothing else creates this.
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {e}", parent.display()))?;
            }
            std::fs::write(&path, &rendered)
                .map_err(|e| format!("writing {}: {e}", path.display()))?;
            eprintln!("corpus status: wrote {}", path.display());
        }
    }

    // A filter that names no corpus is a typo, and silently doing nothing is
    // the worst answer to one -- the caller believes a page was regenerated.
    if let Some(wanted) = only
        && !check
        && !matched
    {
        return Err(format!(
            "no corpus named {wanted:?} has a baseline; pass one of the corpora under \
             crates/dreamvm-cli/tests/oracles/corpus/, or no argument to regenerate every page"
        ));
    }

    if stale.is_empty() {
        if check {
            eprintln!("corpus status: generated pages are current -- ok");
        }
        return Ok(());
    }
    // Name the narrowest command that fixes each page. `corpus-status` with no
    // argument still regenerates all of them.
    let fixes: Vec<String> = stale
        .iter()
        .map(|path| {
            let project = std::path::Path::new(path).file_stem().map_or_else(
                || "<corpus>".to_owned(),
                |stem| stem.to_string_lossy().into(),
            );
            format!("{path}\n      cargo xtask corpus-status {project}")
        })
        .collect();
    Err(format!(
        "generated corpus status pages are stale:\n  {}",
        fixes.join("\n  ")
    ))
}

fn read_suite_status(root: &Path, suite: &SuiteId) -> Result<SuiteStatus, String> {
    let path = suite.baseline_path(root);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    suite_status(&text, suite).map_err(|e| format!("{}: {e}", path.display()))
}

/// One suite's row on the status page, computed from its baseline text alone.
fn suite_status(text: &str, suite: &SuiteId) -> Result<SuiteStatus, String> {
    let parsed: toml::Value = toml::from_str(text).map_err(|e| format!("parsing: {e}"))?;
    let entry = parsed
        .get("suite")
        .and_then(toml::Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(suite.name()))
        })
        .ok_or_else(|| format!("no entry for {suite}"))?;
    let cases = entry
        .get("dream")
        .and_then(toml::Value::as_table)
        .map_or(0, toml::map::Map::len);
    let verdicts = |key: &str| {
        entry
            .get(key)
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default()
    };
    let (otp_v, dream_v) = (verdicts("otp"), verdicts("dream"));
    let oracle_skipped =
        |case: &str| otp_v.get(case).and_then(toml::Value::as_str) == Some("skipped");
    // Over the UNION of both engines' case names: a case the oracle skipped
    // and DREAM never listed is still unknown, and one DREAM alone reports is
    // unknown too when the oracle had nothing to say about it.
    let unknown = otp_v
        .keys()
        .chain(dream_v.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|case| oracle_skipped(case))
        .count();
    let divergences: Vec<(String, String, String)> = entry
        .get("divergence")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|d| {
                    let field = |key: &str| {
                        d.get(key)
                            .and_then(toml::Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    };
                    (field("case"), field("classification"), field("note"))
                })
                .collect()
        })
        .unwrap_or_default();
    // A run that did not finish measured NOTHING, whatever its recovered prefix
    // happens to say. This is the same rule the `unknown` column already
    // encodes for a case the oracle skipped, applied one level up: with no
    // completed reference run there is no comparison, so agreement cannot be
    // claimed and divergence cannot be asserted. Folding a truncated run into
    // the agreement count is precisely how an aborted suite would come to read
    // as a small, healthy one.
    if let Some(incomplete) = incomplete_record(text) {
        return Ok(SuiteStatus {
            name: suite.name().to_owned(),
            path: suite.path.clone(),
            cases,
            agreeing: 0,
            unknown: cases,
            divergences: Vec::new(),
            incomplete: Some(incomplete),
        });
    }
    Ok(SuiteStatus {
        name: suite.name().to_owned(),
        path: suite.path.clone(),
        cases,
        // Agreement is over COMPARED cases only, and so is the divergence
        // count: a recorded difference on a case the oracle skipped is not a
        // divergence either, because there was no reference to differ from.
        // Leaving unknowns in the subtraction would let the page claim more
        // agreements than comparisons.
        agreeing: cases.saturating_sub(unknown).saturating_sub(
            divergences
                .iter()
                .filter(|(c, _, _)| !oracle_skipped(c))
                .count(),
        ),
        unknown,
        divergences,
        incomplete: None,
    })
}

fn render_status(project: &str, suites: &[SuiteStatus], available: usize) -> String {
    let label = match project {
        "otp" => "Erlang/OTP",
        "elixir" => "Elixir",
        "gleam" => "Gleam",
        other => other,
    };
    let total_cases: usize = suites.iter().map(|s| s.cases).sum();
    let total_agree: usize = suites.iter().map(|s| s.agreeing).sum();
    let total_unknown: usize = suites.iter().map(|s| s.unknown).sum();
    let total_compared = total_cases.saturating_sub(total_unknown);
    // A suite whose run aborted before it recovered a single case has zero
    // divergences and zero unknowns, so it would otherwise be counted among the
    // clean ones by arithmetic alone.
    let clean = suites
        .iter()
        // `cases > 0` is load-bearing: a suite that defines no cases has no
        // divergences and no unknowns, so bare arithmetic would file it as
        // perfectly agreeing. Same trap the partial records already close.
        .filter(|s| {
            s.cases > 0 && s.divergences.is_empty() && s.unknown == 0 && s.incomplete.is_none()
        })
        .count();
    let partial: Vec<&SuiteStatus> = suites.iter().filter(|s| s.incomplete.is_some()).collect();

    let mut out = String::new();
    out.push_str(&format!("# {label} conformance status\n\n"));
    // The command that regenerates THIS page, not the one that regenerates
    // every page. A reader who has just seen this file go stale wants the
    // narrowest thing that fixes it, and the whole-tier command re-reads every
    // baseline in the repo to rewrite one file. Note the hyphen: `corpus
    // status` with a space is a different (and unrecognised) subcommand.
    out.push_str(&format!(
        "**Generated by `cargo xtask corpus-status {project}` — do not edit.** The source of \
         truth is the\nper-case baselines under \
         `crates/dreamvm-cli/tests/oracles/corpus/{project}/`, and the integrity\ntier fails \
         when this page drifts from them.\n\n"
    ));
    out.push_str(&format!(
        "Each suite below is {label}'s **own** test suite, run unmodified on both C BEAM and\n\
         DREAM. A case only appears as a divergence when the two engines *disagree*: anything\n\
         that fails identically on both — a missing host capability, an absent C artifact — is\n\
         not DREAM's and is not listed.\n\n\
         A case the upstream engine *skipped* is **Unknown**, not agreement. The oracle\n\
         is the reference, so when it skips there is nothing to compare against and\n\
         DREAM's behaviour there cannot be called right or wrong — even if DREAM ran the\n\
         case and produced a confident-looking answer. Folding those into the agreement\n\
         count is how a suite that measured nothing reports as perfect.\n\n\
         A suite whose run *did not finish* is a **partial record**, not a baseline. Its\n\
         cases are all counted as Unknown for the same reason: with no completed reference\n\
         run there is nothing to compare against, so a truncated run cannot report\n\
         agreement. Those suites are listed under **Suites that did not finish** below.\n\n"
    ));
    out.push_str(&format!(
        "{} suites, {total_cases} cases. **{total_compared} actually compared**, of which \
         {total_agree} agree with C BEAM. {clean} suites are fully compared and fully \
         agreeing.\n\n",
        suites.len()
    ));
    if total_unknown > 0 {
        out.push_str(&format!(
            "**{total_unknown} case(s) are Unknown: the upstream engine skipped them, or the \
             run they belong to did not finish, so nothing was measured.** Not a divergence \
             and not a defect on its own — but not coverage either. A skip is only free when \
             it is genuinely environmental, and when it comes from setup this harness does not \
             perform it turns real coverage into silence. The `Unknown` column says which \
             suites carry it.\n\n"
        ));
    }
    if available > suites.len() {
        out.push_str(&format!(
            "**Coverage: {} of {available} suites in the fetched corpus have a baseline; \
             {} do not.** A suite without one has not been run against DREAM at all, so \
             nothing above speaks for it either way.\n\n",
            suites.len(),
            available - suites.len()
        ));
    }
    if !partial.is_empty() {
        out.push_str(&format!(
            "**{} of those entries are partial record(s): the suite has a file, but the run \
             behind it aborted.** Coverage counts them because a suite DREAM cannot finish is \
             data about the suite and belongs in the corpus. Nothing else does: they report no \
             agreement, no divergence, and `cargo xtask corpus run` will not compare against \
             them.\n\n",
            partial.len()
        ));
    }

    // The in-corpus path, not just the basename: thirteen Elixir `_test.exs`
    // names and five OTP `_SUITE.erl` names repeat across directories, so a
    // table keyed by basename alone would show the same row label twice with
    // no way to tell which suite each one is.
    out.push_str(
        "| Suite | In corpus | Cases | Compared | Agreeing | Divergent | Unknown |\n\
         |---|---|---:|---:|---:|---:|---:|\n",
    );
    for suite in suites {
        // The marker rides in the row itself rather than only in the section
        // below, because the numbers on a partial row are all zeroes and zeroes
        // read as "small and healthy" unless the row says otherwise.
        let marker = if suite.incomplete.is_some() {
            " (did not finish)"
        } else {
            ""
        };
        out.push_str(&format!(
            "| `{}`{marker} | `{}` | {} | {} | {} | {} | {} |\n",
            suite.name,
            suite.path,
            suite.cases,
            suite.cases.saturating_sub(suite.unknown),
            suite.agreeing,
            suite
                .cases
                .saturating_sub(suite.unknown)
                .saturating_sub(suite.agreeing),
            suite.unknown
        ));
    }

    if !partial.is_empty() {
        out.push_str("\n## Suites that did not finish\n\n");
        out.push_str(
            "An engine stopped part way through each of these, so the suite has a partial\n\
             record instead of a baseline. The cases it reached are kept in the file because\n\
             they are real measurements, but the run measured nothing end to end: none of it\n\
             is counted as agreement anywhere on this page. The abort itself carries a\n\
             register classification, exactly as a divergence does.\n\n",
        );
        for suite in &partial {
            let Some(incomplete) = suite.incomplete.as_ref() else {
                continue;
            };
            out.push_str(&format!("### `{}`\n\n`{}`\n\n", suite.name, suite.path));
            for (engine, reason, recovered) in &incomplete.aborts {
                out.push_str(&format!(
                    "- `{engine}` stopped: **{reason}**, after {recovered} case(s).\n"
                ));
            }
            let classification = if incomplete.classification.is_empty() {
                "UNCLASSIFIED"
            } else {
                &incomplete.classification
            };
            // The note is its own paragraph rather than a list item. A note
            // explaining why a suite cannot run is several sentences and often
            // several paragraphs, and hanging that off a bullet turns its blank
            // lines into a broken list.
            out.push_str(&format!("\n**{classification}.** "));
            // Baseline notes are written in the Rust/TOML house style, which
            // spells an em-dash `--`; this page is checked by `check-doc-style`.
            out.push_str(&incomplete.note.trim().replace(" -- ", " — "));
            out.push('\n');
        }
    }

    out.push_str("\n## Divergences\n\n");
    out.push_str(
        "Classified with the [parity register](otp-parity-gaps.md)'s taxonomy. **ADDRESS** is a\n\
         gap to close; **DEFERRED** has a verified external constraint; **OUT-OF-DOMAIN** is a\n\
         durable boundary; an **Intentional deviation** is a deliberate difference; **VERIFY**\n\
         still needs proof either way.\n\n",
    );
    if suites.iter().all(|s| s.divergences.is_empty()) {
        out.push_str("None.\n");
        return out;
    }
    for suite in suites {
        if suite.divergences.is_empty() {
            continue;
        }
        out.push_str(&format!("### `{}`\n\n`{}`\n\n", suite.name, suite.path));
        for (case, classification, note) in &suite.divergences {
            out.push_str(&format!("- **`{case}`** — {classification}. "));
            // Baseline notes are written in the Rust/TOML house style, which
            // spells an em-dash `--`. This page is markdown and is checked by
            // `check-doc-style`, so normalise on the way out rather than
            // constraining how the notes are written.
            out.push_str(&note.trim().replace(" -- ", " — "));
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// Every suite the fetched corpora offer, keyed by corpus and identified by
/// its path within that corpus.
///
/// The path rather than the basename: a basename repeats across apps, and a
/// candidate list keyed by one cannot tell `lib/elixir/test/.../supervisor_test.exs`
/// from `lib/ex_unit/test/.../supervisor_test.exs`.
/// Suite files the upstream project SHIPS, from its own git index.
///
/// A suite is a file upstream tracks, not any file that happens to match the
/// suffix under the checkout. The distinction is not academic: the Elixir
/// runner sets its working directory to the suite's own directory *inside the
/// pinned checkout*, so Mix's own tests write scratch projects into
/// `lib/mix/tmp/` while they run -- and a plain filesystem walk then offers
/// `lib/mix/tmp/new sup/hello_world/test/hello_world_test.exs` as a
/// conformance suite. Seven of them had appeared already. They can never
/// baseline (they are `mix new` output, not upstream tests), they inflate the
/// coverage denominator, and the set GROWS every time the corpus runs, so the
/// count drifts on its own.
///
/// Reading the index also makes the enumeration idempotent under a dirty
/// checkout, which is the property the coverage check needs: "every suite has
/// a baseline" only means something when "every suite" is a fixed set.
///
/// The walk stays authoritative for WHICH directories hold suites -- it
/// encodes that `_data` trees are a suite's inputs rather than suites, and
/// the corpora are sparse checkouts whose index lists paths that are not on
/// disk at all (OTP's index carries 843 `_SUITE.erl` entries against 268
/// present). The git index is used only to answer a different question: is
/// this file one upstream ships, or one we generated? Intersecting the two
/// keeps both rules doing the job it is good at.
///
/// A checkout with no usable index degrades to the walk alone, so a corpus
/// materialised some other way still enumerates -- with the scratch files back,
/// which is the pre-existing behaviour rather than a new failure.
fn tracked_matching(checkout: &Path, suffix: &str) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    collect_matching(checkout, checkout, suffix, &mut paths)?;

    let listed = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["ls-files", "-z", "--"])
        .arg(format!("*{suffix}"))
        .output();
    let Ok(output) = listed else {
        return Ok(paths);
    };
    if !output.status.success() {
        return Ok(paths);
    }
    let tracked: BTreeSet<String> = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.replace('\\', "/"))
        .collect();
    // An empty index is indistinguishable from "git ran but this is not the
    // checkout we think it is", so treat it as a reason to keep the walk's
    // answer rather than as an answer that everything is untracked.
    if tracked.is_empty() {
        return Ok(paths);
    }
    paths.retain(|path| tracked.contains(path));
    Ok(paths)
}

fn candidate_suites(root: &Path) -> Result<BTreeMap<String, Vec<SuiteId>>, String> {
    let matrix = OtpMatrix::load(root)?;
    let mut found: BTreeMap<String, Vec<SuiteId>> = BTreeMap::new();
    for corpus in &matrix.corpora {
        let Ok(checkout) = crate::upstream_corpus::materialize(root, corpus) else {
            continue;
        };
        let suffix = if corpus.name == "elixir" {
            "_test.exs"
        } else {
            "_SUITE.erl"
        };
        let mut paths = tracked_matching(&checkout, suffix)?;
        paths.sort();
        paths.dedup();
        found.entry(corpus.name.clone()).or_default().extend(
            paths
                .into_iter()
                .map(|path| SuiteId::new(&corpus.name, path)),
        );
    }
    // Baselined ecosystem packages are candidates too. They live in a
    // different manifest because they version independently of the toolchain,
    // but once a package records per-case verdicts its files are exactly the
    // same kind of object as an upstream suite -- and without this, every
    // package baseline reads as an "orphan naming a suite the corpus no longer
    // has".
    for package in crate::ecosystem::load(root)?
        .into_iter()
        .filter(|package| package.tier == "baselined")
    {
        let Ok(checkout) = crate::upstream_corpus::materialize_repo(
            root,
            &package.name,
            &package.repo,
            &package.commit,
            &package.paths,
        ) else {
            continue;
        };
        let project = package
            .paths
            .first()
            .filter(|first| first.as_str() != ".")
            .map_or(checkout.clone(), |first| checkout.join(first));
        let tests = project.join("test");
        let mut paths = Vec::new();
        collect_matching(&tests, &tests, "_test.exs", &mut paths)?;
        paths.sort();
        found.entry(package.name.clone()).or_default().extend(
            paths
                .into_iter()
                .map(|path| SuiteId::new(&package.name, format!("test/{path}"))),
        );
    }

    for ids in found.values_mut() {
        ids.sort();
        ids.dedup();
    }
    Ok(found)
}

fn collect_matching(
    checkout: &Path,
    dir: &Path,
    suffix: &str,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            // `_data` directories hold a suite's fixtures, including
            // deliberately-broken suites that Common Test runs *at* rather than
            // runs. They are inputs, not candidates.
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with("_data") || name == ".git" {
                continue;
            }
            collect_matching(checkout, &path, suffix, out)?;
            continue;
        }
        let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
            continue;
        };
        if file.ends_with(suffix)
            && let Ok(relative) = path.strip_prefix(checkout)
        {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// The classifications a recorded divergence may carry, drawn verbatim from
/// the parity register's taxonomy in `docs/reference/otp-parity-gaps.md`.
///
/// A closed set rather than free text: the whole point of classifying is that
/// the register and the baselines can be read together, and a baseline that
/// invents its own vocabulary is back to free-form prose that nothing can
/// audit. `UNCLASSIFIED` is deliberately absent -- it is the placeholder a
/// re-record writes for a divergence nobody has looked at yet, and the check
/// below exists to make that state loud rather than durable.
const TAXONOMY: [&str; 6] = [
    "ADDRESS",
    "VERIFY",
    "FEATURE-FLAG",
    "DEFERRED",
    "OUT-OF-DOMAIN",
    "Intentional deviation",
];

/// The suite-level classification a baseline may carry, with its reason.
///
/// Read from the two top-level keys rather than from inside `[[suite]]`, so it
/// sits with the provenance a reader already sees in the first screen of the
/// file, and so `write_baseline` carries it forward with the same read that
/// carries the per-case notes.
fn suite_classification(text: &str) -> Option<(String, String)> {
    let value = toml::from_str::<toml::Value>(text).ok()?;
    let classification = value.get("suite_classification")?.as_str()?.to_owned();
    let note = value
        .get("suite_classification_note")
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    Some((classification, note))
}

/// `cargo xtask check-corpus-classification` -- no recorded divergence is
/// still `UNCLASSIFIED`.
///
/// Nothing else enforces the discipline the baseline format was designed
/// around. A re-record stamps `UNCLASSIFIED` on every divergence nobody has
/// classified yet, which is the right default -- it is honest about what is
/// known -- but only if something eventually reads it. Without this check the
/// baselines become exactly what the module doc says they must not be: the
/// place parity bugs retire.
///
/// ## Why suite-level classification exists
///
/// Per-case classification is reviewable at four divergences and unenforceable
/// at two thousand, and the realistic failure under that pressure is
/// bulk-stamping `OUT-OF-DOMAIN` across a suite to unblock the gate -- which
/// destroys the taxonomy's meaning far more thoroughly than leaving it
/// unclassified would. A whole suite that is off-target for a structural
/// reason (`driver_SUITE` against ADR 0025's C-NIF boundary) is therefore one
/// human decision recorded once, and per-case classification is demanded only
/// inside suites that are genuinely on target.
///
/// The suite-level escape is deliberately coarse: it takes the WHOLE suite out
/// of per-case review, so using it on a suite that is mostly on-target hides
/// real gaps in the same breath. That trade is the reason it carries a
/// mandatory note.
pub(crate) fn cmd_check_corpus_classification() -> Result<(), String> {
    let root = workspace_root()?;
    let mut unclassified: Vec<(String, String)> = Vec::new();
    let mut off_taxonomy: Vec<(String, String, String)> = Vec::new();
    let mut suite_wide = 0usize;
    let mut classified = 0usize;
    let mut partial = 0usize;

    for suite in baselined_suites(&root)? {
        let path = suite.baseline_path(&root);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        // A partial record is out of per-case review by construction: half its
        // divergences are "the engine that was killed never reached this case",
        // which no taxonomy entry can make true or false. What DOES need
        // classifying is the abort, and it needs it for the same reason a
        // divergence does -- otherwise the corpus becomes the place a suite
        // DREAM cannot run quietly retires.
        if let Some(incomplete) = incomplete_record(&text) {
            partial += 1;
            if incomplete.classification == "UNCLASSIFIED" || incomplete.classification.is_empty() {
                unclassified.push((suite.qualified(), "<incomplete run>".to_owned()));
            } else if !TAXONOMY.contains(&incomplete.classification.as_str()) {
                off_taxonomy.push((
                    suite.qualified(),
                    "<incomplete run>".to_owned(),
                    incomplete.classification,
                ));
            } else if incomplete.note.is_empty() {
                return Err(format!(
                    "{}: `[incomplete] classification = \"{}\"` with no `note`. A suite whose \
                     run aborts is recorded rather than left out precisely so the reason lives \
                     with the suite; a bare classification records nothing.",
                    suite.qualified(),
                    incomplete.classification
                ));
            }
            continue;
        }
        if let Some((classification, note)) = suite_classification(&text) {
            if !TAXONOMY.contains(&classification.as_str()) {
                off_taxonomy.push((suite.qualified(), "<suite>".to_owned(), classification));
                continue;
            }
            // A suite-level classification silences per-case review for the
            // whole suite, so it must say why in the file itself. A bare
            // `OUT-OF-DOMAIN` with no reason is the bulk-stamp this design
            // exists to prevent.
            if note.is_empty() {
                return Err(format!(
                    "{}: suite_classification = \"{classification}\" with no \
                     `suite_classification_note`. A suite-level classification takes the whole \
                     suite out of per-case review, so it has to record the structural reason \
                     (which boundary, which ADR).",
                    suite.qualified()
                ));
            }
            suite_wide += 1;
            continue;
        }
        for (case, (classification, _)) in retained_classifications(&text) {
            if classification == "UNCLASSIFIED" {
                unclassified.push((suite.qualified(), case));
            } else if !TAXONOMY.contains(&classification.as_str()) {
                off_taxonomy.push((suite.qualified(), case, classification));
            } else {
                classified += 1;
            }
        }
    }

    eprintln!(
        "corpus classification: {classified} case(s) classified, {suite_wide} suite(s) \
         classified whole, {partial} partial record(s), {} unclassified, {} off-taxonomy",
        unclassified.len(),
        off_taxonomy.len()
    );
    if !off_taxonomy.is_empty() {
        for (suite, case, classification) in off_taxonomy.iter().take(20) {
            eprintln!("  off-taxonomy: {suite} :: {case} = \"{classification}\"");
        }
        return Err(format!(
            "{} recorded classification(s) are not in the parity register's taxonomy ({}). The \
             baselines and the register are read together; a private vocabulary in one of them \
             cannot be audited against the other.",
            off_taxonomy.len(),
            TAXONOMY.join(", ")
        ));
    }
    if !unclassified.is_empty() {
        for (suite, case) in unclassified.iter().take(20) {
            eprintln!("  unclassified: {suite} :: {case}");
        }
        if unclassified.len() > 20 {
            eprintln!("  ... and {} more", unclassified.len() - 20);
        }
        return Err(format!(
            "{} recorded divergence(s) are still UNCLASSIFIED. Classify each one in its baseline \
             with a taxonomy entry and a note saying what DREAM does differently, or -- when a \
             whole suite is off-target for one structural reason -- set `suite_classification` \
             and `suite_classification_note` at the top of that baseline. An `<incomplete run>` \
             entry is the abort itself: fill in `[incomplete] classification` and `note` with \
             why the suite cannot finish.",
            unclassified.len()
        ));
    }
    Ok(())
}

/// `cargo xtask corpus-coverage [--check]` -- every candidate suite has a
/// baseline.
///
/// One set comparison between the fetched corpus and the committed baselines,
/// both of which already exist. There is deliberately no inventory file, no
/// exclusion list and no "pending" state: the baselines ARE the inventory, and
/// a second bookkeeping artifact is exactly the thing that goes stale and gets
/// forgotten -- the failure this check exists to prevent.
///
/// A suite DREAM cannot currently run is not a special case. That is data about
/// the suite, so it belongs in the suite's own baseline with a register
/// classification, exactly like any other recorded divergence.
pub(crate) fn cmd_corpus_coverage(check: bool) -> Result<(), String> {
    let root = workspace_root()?;
    let baselined: BTreeSet<SuiteId> = baselined_suites(&root)?.into_iter().collect();
    let candidates = candidate_suites(&root)?;

    let mut missing_total = 0usize;
    let mut partial_total = 0usize;
    let mut report = String::new();
    for (project, ids) in &candidates {
        let missing = ids.iter().filter(|id| !baselined.contains(*id)).count();
        missing_total += missing;
        // Counted as present, and reported separately in the same breath.
        // Coverage asks whether every suite is REPRESENTED, which a partial
        // record satisfies; it would be a different check, silently, if
        // "covered" also came to mean "measured".
        let partial = ids
            .iter()
            .filter(|id| baselined.contains(*id))
            .filter(|id| partial_record_summary(&root, id).ok().flatten().is_some())
            .count();
        partial_total += partial;
        report.push_str(&format!(
            "  {project}: {} of {} suites baselined, {missing} without one, {partial} partial \
             record(s) of a run that did not finish\n",
            ids.len() - missing,
            ids.len(),
        ));
    }
    // A baseline recorded as COMPLETE whose two engines did not reach the same
    // cases. See [`engine_case_asymmetry`] for why that is evidence rather
    // than a curiosity.
    let mut asymmetric: Vec<String> = Vec::new();
    for suite in &baselined {
        let path = suite.baseline_path(&root);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(report) = engine_case_asymmetry(&text, suite)? {
            asymmetric.push(report);
        }
    }

    // A baseline whose suite is no longer in the corpus is the other direction:
    // the version moved under us.
    let all_candidates: BTreeSet<&SuiteId> = candidates.values().flatten().collect();
    let orphaned: Vec<&SuiteId> = baselined
        .iter()
        .filter(|id| !all_candidates.contains(id))
        .collect();

    eprint!("corpus coverage:\n{report}");
    if partial_total > 0 {
        eprintln!(
            "  {partial_total} of those baseline(s) are PARTIAL: the suite is represented, but \
             the run behind it aborted, so it measures nothing. `cargo xtask corpus-status` \
             lists them under \"Suites that did not finish\"."
        );
    }
    if !orphaned.is_empty() {
        eprintln!(
            "  orphaned baselines (suite gone from the corpus): {}",
            orphaned
                .iter()
                .map(|id| id.qualified())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !asymmetric.is_empty() {
        eprintln!(
            "  {} baseline(s) claim a finished run whose two engines did not reach the same \
             cases:\n{}",
            asymmetric.len(),
            asymmetric.join("\n")
        );
    }
    if check && (missing_total > 0 || !orphaned.is_empty()) {
        return Err(format!(
            "{missing_total} corpus suite(s) have no baseline and {} baseline(s) name a suite the \
             corpus no longer has. Record each with `cargo xtask corpus regen <suite>`; a suite \
             DREAM cannot run is recorded with a classification, not left out.",
            orphaned.len()
        ));
    }
    if check && !asymmetric.is_empty() {
        return Err(format!(
            "{} baseline(s) are recorded as COMPLETE but their two engines did not reach the \
             same cases. One of them stopped short, and the file does not say so, which is \
             exactly the claim the completeness gates exist to stop being made silently. \
             Re-record each with `cargo xtask corpus regen <suite>`: a run that truly did not \
             finish records an `[incomplete]` table, and a suite whose engines genuinely \
             disagree about which cases exist is a structural judgement that belongs in \
             `suite_classification` with its reason.",
            asymmetric.len()
        ));
    }
    Ok(())
}

/// A COMPLETE baseline whose two engines did not reach the same TEST CASES,
/// rendered for a terminal; `None` when the record is symmetric or already
/// honest about not having finished.
///
/// The two engines run the same `.beam` through the same runner, so which test
/// cases each reaches is a property of the suite rather than of the engine.
/// When those sets differ inside a record that claims to have finished, one of
/// the runs stopped short and nothing in the file says so. That is the claim
/// the completeness gates refuse at record time, caught here for the records
/// written before those gates existed and for the ExUnit corpora the gates
/// cannot reach: `ets_SUITE` recorded 166 oracle cases against 2 of DREAM's
/// and `global_SUITE` 44 against 1, and both read on the status page as
/// ordinary small suites, because the per-suite case count is DREAM's alone.
///
/// Common Test's own fixtures are excluded from the comparison, and that
/// exclusion is load-bearing rather than tidiness. A suite whose
/// `init_per_suite` is SKIPPED under one engine is auto-skipped whole, and
/// Common Test then never enters a group, so it writes no `init_per_group` or
/// `end_per_group` at all -- while the other engine, which got in, writes
/// both. `net_SUITE` does exactly that: eleven test cases on each side, every
/// one of DREAM's skipped behind a skipped `init_per_suite`, and two fixture
/// keys the oracle has that DREAM does not. That run finished. Counting
/// fixtures would call it truncated, which is the false positive that would
/// make this check unusable. How often the framework entered a group is
/// bookkeeping; which cases each engine reached is the measurement.
///
/// A record carrying `[incomplete]` is skipped because it already says so. A
/// record carrying `suite_classification` is skipped because a structural
/// judgement, with the reason that field requires, has already taken the whole
/// suite out of per-case review.
fn engine_case_asymmetry(text: &str, suite: &SuiteId) -> Result<Option<String>, String> {
    if incomplete_record(text).is_some() || suite_classification(text).is_some() {
        return Ok(None);
    }
    let parsed: toml::Value =
        toml::from_str(text).map_err(|e| format!("{}: parsing: {e}", suite.qualified()))?;
    let Some(entry) = parsed
        .get("suite")
        .and_then(toml::Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(suite.name()))
        })
    else {
        return Ok(None);
    };
    let cases = |key: &str| -> BTreeSet<String> {
        entry
            .get(key)
            .and_then(toml::Value::as_table)
            .map(|table| {
                table
                    .keys()
                    .filter(|case| !is_ct_fixture(case))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    };
    let (otp, dream) = (cases("otp"), cases("dream"));
    if otp == dream {
        return Ok(None);
    }
    let render = |missing: Vec<&String>| -> String {
        let shown: Vec<&str> = missing.iter().take(4).map(|case| case.as_str()).collect();
        match missing.len() {
            0 => String::new(),
            n if n > shown.len() => format!("{} (and {} more)", shown.join(", "), n - shown.len()),
            _ => shown.join(", "),
        }
    };
    let only_otp: Vec<&String> = otp.difference(&dream).collect();
    let only_dream: Vec<&String> = dream.difference(&otp).collect();
    let mut line = format!(
        "    {}: {} oracle test case(s), {} DREAM test case(s)",
        suite.qualified(),
        otp.len(),
        dream.len()
    );
    if !only_otp.is_empty() {
        line.push_str(&format!(
            "\n      only the oracle ran: {}",
            render(only_otp)
        ));
    }
    if !only_dream.is_empty() {
        line.push_str(&format!("\n      only DREAM ran: {}", render(only_dream)));
    }
    Ok(Some(line))
}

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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::collections::BTreeMap;

    use super::{
        Abort, AbortReason, BaselineProvenance, DRIVER, Engine, RecordedDream, SuiteId, SuiteLog,
        SuiteStatus, Verdict, comparable_reasons, diff_against_baseline, divergent_cases,
        driver_verdict, engine_case_asymmetry, included_headers, incomplete_record,
        normalise_reason, parse_baseline, parse_suite_log_text, qualified_modules, render_baseline,
        render_status, suite_status, toml_multiline, unfinished_tail,
    };

    fn provenance() -> BaselineProvenance {
        BaselineProvenance {
            corpus_repo: "https://github.com/erlang/otp".to_owned(),
            corpus_tag: "OTP-29.0.5".to_owned(),
            corpus_commit: "5cf5f97".to_owned(),
            otp_version: "29.0.5".to_owned(),
        }
    }

    fn verdicts(cases: &[(&str, Verdict)]) -> SuiteLog {
        SuiteLog::verdicts_only(
            cases
                .iter()
                .map(|(case, verdict)| ((*case).to_owned(), *verdict))
                .collect(),
        )
    }

    /// What a baseline would hold about a run, without the trip through TOML.
    ///
    /// Scoped by [`comparable_reasons`], the same way the renderer scopes it,
    /// so a test of the comparison is not quietly testing a different table
    /// from the one that gets written. That the trip through TOML preserves it
    /// is a separate test, because it is a separate risk.
    fn recorded_dream(log: &SuiteLog) -> RecordedDream {
        RecordedDream {
            verdicts: log
                .verdicts
                .iter()
                .map(|(case, verdict)| (case.clone(), verdict.as_str().to_owned()))
                .collect(),
            reasons: comparable_reasons(log)
                .into_iter()
                .map(|(case, reason)| (case.clone(), reason.clone()))
                .collect(),
        }
    }

    /// A suite killed part way through is the case the whole partial-record
    /// shape exists for: the file has to exist, has to parse, has to say which
    /// engine stopped and why, and has to keep the cases that DID run. Before
    /// this, `corpus regen` wrote nothing at all and the suite had no entry in
    /// the corpus to hold any of it.
    /// The line that names the cause is the FIRST one. DREAM's boot-eval wedge
    /// prints `waiting on <waiter>` and then a snapshot of every live process,
    /// and a tail-only trim spent its whole budget on the snapshot: three
    /// committed partial records say a suite wedged without saying on what.
    #[test]
    fn an_over_long_abort_keeps_the_line_that_names_the_cause() {
        let detail = format!(
            "boot script: driver wedged after the run queue drained, waiting on a quiescent \
             node\nlive processes:\n{}\n  pid=884 kind=task status=Waiting",
            "  pid=91 kind=task status=Waiting module=test_server:run_test_case_msgloop/1\n"
                .repeat(200)
        );
        let abort = Abort::new(Engine::Dream, AbortReason::Exit, detail);

        assert!(
            abort.detail.contains("waiting on a quiescent node"),
            "the waiter must survive the trim, got: {}",
            abort.detail
        );
        assert!(
            abort.detail.contains("pid=884"),
            "the end of the run must survive too, got: {}",
            abort.detail
        );
        assert!(
            abort.detail.contains("characters elided"),
            "an elision must say it happened, got: {}",
            abort.detail
        );
    }

    /// A detail that fits is kept whole, with no elision marker to read as a
    /// cut that did not happen.
    #[test]
    fn a_short_abort_detail_is_kept_whole() {
        let abort = Abort::new(Engine::Dream, AbortReason::Exit, "boot script: halted");
        assert_eq!(abort.detail, "boot script: halted");
    }

    #[test]
    fn an_aborted_run_records_what_happened_and_what_survived() {
        let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
        let otp = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok), ("c", Verdict::Ok)]);
        let dream = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Failed)]);
        let abort = Abort::new(
            Engine::Dream,
            AbortReason::Timeout,
            "timed out after 2700s: `\\X` was the last thing it printed",
        );

        let rendered = render_baseline(
            &suite,
            &provenance(),
            &otp,
            &dream,
            Duration::from_secs(300),
            std::slice::from_ref(&abort),
            None,
        );

        let parsed: toml::Value = toml::from_str(&rendered).expect("a partial record must parse");
        // The two cases DREAM reached are real measurements and are kept.
        let recovered = parsed["suite"][0]["dream"]
            .as_table()
            .expect("dream verdicts");
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered["a"].as_str(), Some("ok"));

        let record = incomplete_record(&rendered).expect("the record says it is incomplete");
        assert_eq!(
            record.aborts,
            vec![("dream".to_owned(), "timeout".to_owned(), 2)]
        );
        // Nobody has looked at it yet, and that is what the file says.
        assert_eq!(record.classification, "UNCLASSIFIED");
        // Visible at a glance, on the first line, before any verdict.
        assert!(rendered.starts_with("# INCOMPLETE RUN."), "{rendered}");
    }

    /// A partial record embeds what the killed engine last printed, and a BEAM
    /// writing a crash report emits ANSI escapes and carriage returns. TOML
    /// forbids a raw control character in a basic string, so one of those would
    /// produce a baseline nothing in this module can read.
    #[test]
    fn a_control_character_in_captured_output_survives_a_round_trip() {
        let captured = "\u{1b}[31merror\u{1b}[0m\r\nline two\tindented\u{0}";
        let document = format!("detail = \"\"\"\n{}\n\"\"\"\n", toml_multiline(captured));

        let parsed: toml::Value = toml::from_str(&document).expect("captured output must parse");
        assert_eq!(
            parsed["detail"]
                .as_str()
                .expect("detail is a string")
                .trim(),
            captured.trim()
        );
    }

    /// A partial record cannot report agreement. A truncated run has no
    /// completed reference to compare against, so its cases are Unknown for the
    /// same reason a case the oracle skipped is: nothing was measured.
    #[test]
    fn a_partial_record_reports_no_agreement() {
        let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
        let both = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok)]);
        let complete = render_baseline(
            &suite,
            &provenance(),
            &both,
            &both,
            Duration::from_secs(300),
            &[],
            None,
        );
        let status = suite_status(&complete, &suite).expect("complete status");
        assert_eq!((status.cases, status.agreeing, status.unknown), (2, 2, 0));

        let partial = render_baseline(
            &suite,
            &provenance(),
            &both,
            &both,
            Duration::from_secs(300),
            &[Abort::new(Engine::Dream, AbortReason::Timeout, "killed")],
            None,
        );
        let status = suite_status(&partial, &suite).expect("partial status");
        assert_eq!((status.cases, status.agreeing, status.unknown), (2, 0, 2));
        assert!(status.divergences.is_empty());
        assert!(status.incomplete.is_some());
    }

    /// The page has to say so too. Every number on a partial row is a zero, and
    /// zeroes read as "small and healthy" unless the row is marked.
    #[test]
    fn the_status_page_names_a_suite_that_did_not_finish() {
        let page = render_status(
            "otp",
            &[SuiteStatus {
                name: "io_SUITE.erl".to_owned(),
                path: "lib/stdlib/test/io_SUITE.erl".to_owned(),
                cases: 41,
                agreeing: 0,
                unknown: 41,
                divergences: Vec::new(),
                incomplete: Some(super::IncompleteRecord {
                    classification: "ADDRESS".to_owned(),
                    note: "a process parks in `file_io_server`".to_owned(),
                    aborts: vec![("dream".to_owned(), "timeout".to_owned(), 41)],
                }),
            }],
            1,
        );

        assert!(page.contains("`io_SUITE.erl` (did not finish)"), "{page}");
        assert!(page.contains("## Suites that did not finish"), "{page}");
        assert!(page.contains("**timeout**, after 41 case(s)"), "{page}");
        // Not counted as agreeing, and not counted among the clean suites.
        assert!(page.contains("of which 0 agree with C BEAM"), "{page}");
        assert!(
            page.contains("0 suites are fully compared and fully agreeing"),
            "{page}"
        );
    }

    /// A run that finally completes replaces the partial record outright. A
    /// leftover `[incomplete]` table would keep the suite out of comparison
    /// forever, which is the stale-state failure this shape has to avoid.
    #[test]
    fn a_completed_re_record_leaves_no_partial_state_behind() {
        let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
        let cases = verdicts(&[("a", Verdict::Ok)]);
        let partial = render_baseline(
            &suite,
            &provenance(),
            &cases,
            &cases,
            Duration::from_secs(300),
            &[Abort::new(Engine::Dream, AbortReason::Timeout, "killed")],
            None,
        );

        let completed = render_baseline(
            &suite,
            &provenance(),
            &cases,
            &cases,
            Duration::from_secs(300),
            &[],
            Some(&partial),
        );

        assert!(incomplete_record(&completed).is_none(), "{completed}");
        assert!(!completed.contains("INCOMPLETE RUN"), "{completed}");
        assert!(
            suite_status(&completed, &suite)
                .expect("status")
                .incomplete
                .is_none()
        );
    }

    /// The judgement about WHY a suite cannot finish is the human contribution
    /// to a partial record, so a second harvest that aborts the same way must
    /// not ask for it again. It is carried inside `[incomplete]` rather than in
    /// `suite_classification` precisely so that the test above can delete it.
    #[test]
    fn an_abort_classification_survives_a_second_failed_harvest() {
        let suite = SuiteId::new("otp", "lib/stdlib/test/io_SUITE.erl");
        let cases = verdicts(&[("a", Verdict::Ok)]);
        let classified = "corpus = \"otp\"\nsuite_path = \"lib/stdlib/test/io_SUITE.erl\"\n\
             [incomplete]\nclassification = \"ADDRESS\"\nnote = \"\"\"\nparks in \
             `file_io_server`\n\"\"\"\n\n[[suite]]\nname = \"io_SUITE.erl\"\n";

        let again = render_baseline(
            &suite,
            &provenance(),
            &cases,
            &cases,
            Duration::from_secs(300),
            &[Abort::new(Engine::Dream, AbortReason::Timeout, "killed")],
            Some(classified),
        );

        let record = incomplete_record(&again).expect("still incomplete");
        assert_eq!(record.classification, "ADDRESS");
        assert_eq!(record.note, "parks in `file_io_server`");
    }

    /// A classification note quotes what DREAM actually did, which is often a
    /// regex or an escape, so a backslash in a note is routine. Writing one
    /// unescaped into a TOML multi-line basic string produces a file nothing
    /// can parse -- and because `write_baseline` reads the previous notes and
    /// writes them back, the break lands on the NEXT re-record rather than on
    /// the one that introduced it.
    #[test]
    fn a_note_with_a_backslash_survives_a_round_trip() {
        let note = "`\\X` is `Invalid escape: \\X`, and \"\"\" ends a string";
        let document = format!("note = \"\"\"\n{}\n\"\"\"\n", toml_multiline(note));

        let parsed: toml::Value = toml::from_str(&document).expect("note must parse as TOML");
        assert_eq!(
            parsed["note"].as_str().expect("note is a string").trim(),
            note
        );
    }

    /// A basename is not an identity, so the baseline path must not be built
    /// from one. Elixir ships two `supervisor_test.exs` files and OTP two
    /// `code_SUITE.erl` files; under the old flat `<basename>.toml` scheme the
    /// second one recorded silently overwrote the first.
    #[test]
    fn same_named_suites_get_distinct_baseline_paths() {
        let root = std::path::Path::new("/w");
        let elixir = SuiteId::new("elixir", "lib/elixir/test/elixir/supervisor_test.exs");
        let ex_unit = SuiteId::new("elixir", "lib/ex_unit/test/ex_unit/supervisor_test.exs");

        assert_eq!(elixir.name(), ex_unit.name());
        assert_ne!(elixir.baseline_path(root), ex_unit.baseline_path(root));
        assert!(
            elixir
                .baseline_path(root)
                .ends_with("corpus/elixir/lib/elixir/test/elixir/supervisor_test.toml")
        );
    }

    /// The corpus is the first path component, so a package suite can never
    /// land on an OTP or Elixir baseline even with an identical in-project
    /// path. Phoenix shares three `_test.exs` names with Elixir.
    #[test]
    fn corpora_cannot_collide_with_each_other() {
        let root = std::path::Path::new("/w");
        let elixir = SuiteId::new("elixir", "lib/mix/test/mix/tasks/helpers_test.exs");
        let phoenix = SuiteId::new("phoenix", "test/mix/helpers_test.exs");
        assert_ne!(elixir.baseline_path(root), phoenix.baseline_path(root));
    }

    /// Work directories and node names are keyed by the whole identity too --
    /// two same-named suites running concurrently must not share either.
    #[test]
    fn slug_separates_same_named_suites() {
        let a = SuiteId::new("elixir", "lib/elixir/test/elixir/supervisor_test.exs");
        let b = SuiteId::new("elixir", "lib/ex_unit/test/ex_unit/supervisor_test.exs");
        assert_ne!(a.slug(), b.slug());
        assert!(
            a.slug()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        );
    }

    /// A helper shared across applications is resolved from a real call. This
    /// is `io_proto_SUITE`'s reference to `rtnode`, which lives in
    /// `lib/kernel/test` and without which 29 of its 30 cases never run.
    #[test]
    fn a_call_names_the_module_it_calls() {
        let modules = qualified_modules("check() ->\n    rtnode:run(Commands).\n");
        assert!(modules.contains("rtnode"));
    }

    /// Prose is not a call. `ct:log("~ts: ~s", ...)` inside `rtnode` puts `ts`
    /// immediately before a colon, and `ts` names a module in
    /// `lib/common_test/test_server` whose closure is the whole `ts_*` family.
    #[test]
    fn prose_and_format_strings_name_nothing() {
        let modules = qualified_modules(
            "%% rtnode:run is described here\nlog() ->\n    ct:log(\"~ts: ~s\", [F, D]).\n",
        );
        assert_eq!(
            modules,
            ["ct"].iter().map(|m| (*m).to_owned()).collect(),
            "only the real call survives"
        );
    }

    /// A type annotation and a map update both put a lowercase name
    /// immediately before a colon, and neither is a call.
    #[test]
    fn annotations_and_map_updates_are_not_calls() {
        assert!(qualified_modules("-type t() :: dummy:t().").contains("dummy"));
        assert!(!qualified_modules("-spec f(cleanup::atom()) -> ok.").contains("cleanup"));
        assert!(!qualified_modules("M = Map#{cleanup := true}.").contains("cleanup"));
    }

    /// A `$"` character literal must not open a string: swallowing the rest of
    /// the file would silently drop every call after it.
    #[test]
    fn a_quote_character_literal_does_not_open_a_string() {
        let modules = qualified_modules("f() ->\n    Q = $\",\n    rtnode:run(Q).\n");
        assert!(modules.contains("rtnode"));
    }

    /// A shared helper's own header comes with it: `shell_test_lib` includes
    /// `shell_test_lib.hrl`, and `erlc` fails without it before Common Test
    /// starts. `-include_lib` names an application on the code path and is left
    /// to the pinned OTP.
    #[test]
    fn only_local_includes_are_resolved() {
        let source =
            "-include(\"shell_test_lib.hrl\").\n-include_lib(\"common_test/include/ct.hrl\").\n";
        assert_eq!(included_headers(source), vec!["shell_test_lib.hrl"]);
    }

    /// A finished run's `suite.log` ends on Common Test's trailer, and that is
    /// the only thing that makes it finished.
    ///
    /// The text is a verbatim tail from a real `ct:run_test/1` against the
    /// pinned OTP: five cases across two groups, one of them skipped.
    #[test]
    fn a_log_that_ends_on_the_trailer_is_a_finished_run() {
        let finished = "\
=case          probe_SUITE:end_per_suite
=result        ok
=elapsed       0.000000s
=group_time    0.355s
=== TEST COMPLETE, 4 ok, 0 failed, 1 skipped of 5 test cases

=finished      2026-08-18 22:07:32
=failed        0
=successful    4
=user_skipped  1
=auto_skipped  0
=elapsed_time  451678
";
        assert_eq!(unfinished_tail(finished), None);
    }

    /// The run this whole gate exists for: Common Test's controller was killed
    /// from inside a case, the driver still halted zero, and the log
    /// simply stops in the middle of the case that killed it. Before the gate,
    /// this was recorded as a complete, clean two-case baseline.
    ///
    /// Verbatim from a real run against the pinned OTP.
    #[test]
    fn a_log_that_stops_mid_case_is_not_a_finished_run() {
        let truncated = "\
=case          crash_SUITE:first
=logfile       crash_suite.first.html
=started       2026-08-18 22:09:13
=ended         2026-08-18 22:09:13
=result        ok
=elapsed       0.000000s
=case          crash_SUITE:boom
=logfile       crash_suite.boom.html
=started       2026-08-18 22:09:13
";
        let tail = unfinished_tail(truncated).expect("a log that stops mid-case is unfinished");
        // The evidence travels with the finding, so a reader of the partial
        // record can see where it stopped without going back to the run.
        assert!(tail.contains("crash_SUITE:boom"), "{tail}");
    }

    /// POSITION, not presence, and this is the case that decides between them.
    ///
    /// `test_server_ctrl:init_tester/10` prints `=elapsed_time` as soon as
    /// `ts_tc/3` returns, BEFORE the `case Result of {'EXIT',Reason} ->
    /// report_severe_error(Reason), print(1, "EXIT, reason ~tp", [Reason])`
    /// arm that reports the crash -- and level 1 is at or under the major log's
    /// default threshold of 19, so the report lands in `suite.log` after the
    /// trailer. A gate that searched the file for `=elapsed_time` would call
    /// this run finished, which is precisely backwards.
    ///
    /// The tail is verbatim from the `pg_SUITE` run that first exposed this:
    /// Common Test's controller died adding a float to the atom `died` while
    /// accounting a case's elapsed time, and the recorded baseline claimed a
    /// clean run of the third of the suite that had finished by then.
    #[test]
    fn a_trailer_followed_by_a_crash_report_is_not_a_finished_run() {
        let crashed = "\
=case          pg_SUITE:single
=result        ok
=elapsed_time  1353380
=== EXIT, reason {badarith,
  [{erlang,'+',[1.514905,died],[]},
   {test_server_ctrl,handle_io_and_exits,6,[]}]}
";
        // Stated as an assertion rather than left to prose, so nobody
        // simplifies the gate back into the weaker check it started as.
        assert!(
            crashed.contains(super::CT_TRAILER),
            "searching the file for the trailer would call this run finished"
        );
        assert!(
            unfinished_tail(crashed).is_some(),
            "a trailer with a crash printed after it is not the end of a suite"
        );
    }

    /// A case that runs in two groups is recorded twice, not once.
    ///
    /// This is `pg_SUITE`'s shape reduced to its essentials, and the text is a
    /// real `suite.log` from the pinned OTP: `shared` runs in `alpha` and
    /// passes, then `beta`'s `init_per_group` skips the whole group and Common
    /// Test auto-skips `shared` there. Under one key the later run wins, so a
    /// case that ran and passed is recorded as `skipped` -- unmeasured, on the
    /// status page, when it was measured and it agreed.
    ///
    /// Note also what the auto-skipped entries prove: Common Test writes a
    /// `=case` and a `=result` for a case it never ran. The occurrence count is
    /// therefore a property of the suite's declared case list, not of how far
    /// either engine got, which is what makes numbering by occurrence
    /// comparable across the two engines.
    #[test]
    fn a_case_that_runs_in_two_groups_keeps_both_verdicts() {
        let log = "\
=case          skip_SUITE:init_per_group
=group_props   [{name,alpha}]
=result        ok
=case          skip_SUITE:shared
=result        ok
=case          skip_SUITE:only_alpha
=result        ok
=case          skip_SUITE:end_per_group
=group_props   [{name,alpha}]
=result        ok
=case          skip_SUITE:init_per_group
=group_props   [{name,beta}]
=result        skipped: \"no old release here\"
=case          skip_SUITE:shared
=group_props   [{name,\"beta\"}]
=result        skipped: no old release here
=case          skip_SUITE:only_beta
=group_props   [{name,\"beta\"}]
=result        skipped: no old release here
=elapsed_time  216980
";
        let verdicts = parse_suite_log_text(log).log.verdicts;

        // The pass in `alpha` survives, where it used to be overwritten.
        assert_eq!(verdicts.get("shared"), Some(&Verdict::Ok));
        // And the skip in `beta` is recorded rather than replacing it.
        assert_eq!(verdicts.get("shared #2"), Some(&Verdict::Skipped));
        // A fixture stays collapsed: one key, the last group's verdict, and no
        // per-group row added to every grouped baseline in the corpus.
        assert_eq!(verdicts.get("init_per_group"), Some(&Verdict::Skipped));
        assert!(!verdicts.contains_key("init_per_group #2"));
        // A case that runs once is untouched, which is what keeps this change
        // off every baseline whose suite has no repeats.
        assert_eq!(verdicts.get("only_alpha"), Some(&Verdict::Ok));
    }

    /// Both engines FAILED `logger_env_var_SUITE:logger_filters`, and a
    /// verdict-only comparison called that agreement. They failed for two
    /// unrelated reasons: the reference could not reach its peer node, and
    /// DREAM matched a bare `error`.
    ///
    /// Real text, from the two `suite.log` files one `corpus regen` of that
    /// suite produced. Note that the reference's reason WRAPS where DREAM's
    /// does not -- Common Test breaks the term at whatever column it has left,
    /// so the layout is a property of the reason's length. That is the
    /// difference the comparison must ignore; `{badrpc,nodedown}` against
    /// `error` is the one it must see.
    const OTP_LOGGER_FILTERS: &str = "\
=case          logger_env_var_SUITE:logger_filters
=result        failed: {{badmatch,
                            {ok,{badrpc,nodedown},
                                <0.232.0>,
                                'logger_test_lib-undefined-1539-92006@mizu'}},
                        [{logger_env_var_SUITE,logger_filters,1,
                             [{file,\"logger_env_var_SUITE.erl\"},{line,343}]},
                         {test_server,ts_tc,3,
                             [{file,\"test_server.erl\"},{line,1799}]}]}, [{logger_env_var_SUITE,
                                                                          logger_filters,
                                                                          343},
                                                                         {test_server,
                                                                          ts_tc,
                                                                          1799}]
=elapsed       0.098536s
=elapsed_time  216980
";

    const DREAM_LOGGER_FILTERS: &str = "\
=case          logger_env_var_SUITE:logger_filters
=result        failed: {{badmatch,error},
                        [{logger_env_var_SUITE,logger_filters,1,
                             [{file,\"logger_env_var_SUITE.erl\"},{line,343}]},
                         {test_server,ts_tc,3,
                             [{file,\"test_server.erl\"},{line,1799}]}]}, [{logger_env_var_SUITE,
                                                                          logger_filters,
                                                                          343},
                                                                         {test_server,
                                                                          ts_tc,
                                                                          1799}]
=elapsed       0.010122s
=elapsed_time  216980
";

    /// A term reason is pretty-printed across several lines, and the
    /// continuation carries the part that names the missing thing. Stopping at
    /// the newline records the shape of the answer and drops the answer, which
    /// is exactly the half a reason comparison needs.
    #[test]
    fn a_reason_printed_across_lines_is_read_whole() {
        let log = parse_suite_log_text(OTP_LOGGER_FILTERS).log;

        let reason = log.reasons.get("logger_filters").expect("a reason");
        assert!(
            reason.contains("{badmatch,{ok,{badrpc,nodedown},<pid>,<node>}}"),
            "the continuation lines carry the answer: {reason}"
        );
        // The identities are per-run and the harness gives the two engines
        // different ones on purpose, so they are recorded as their class.
        assert!(!reason.contains("0.232.0"), "{reason}");
        assert!(!reason.contains("@mizu"), "{reason}");
        // And the failing frame, which is what says WHERE, survives intact.
        assert!(reason.contains("{line,343}"), "{reason}");
    }

    /// The verdict still comes from the `=result` line alone. A failure reason
    /// is a term too, and one carrying the word `skip` would turn a recorded
    /// failure into a recorded skip if the joined text decided it.
    #[test]
    fn a_failure_reason_that_says_skip_is_still_a_failure() {
        let log = "\
=case          m_SUITE:a
=result        failed: {{badmatch,
                            {error,skip_all}},
                        [{m_SUITE,a,1,[{file,\"m_SUITE.erl\"},{line,7}]}]}
=elapsed_time  1
";
        let log = parse_suite_log_text(log).log;
        assert_eq!(log.verdicts.get("a"), Some(&Verdict::Failed));
        assert!(
            log.reasons.get("a").is_some_and(|r| r.contains("skip_all")),
            "the reason keeps the word the verdict must ignore"
        );
    }

    /// The blind spot `corpus run` had for as long as it compared verdicts
    /// alone, and the reason this table is recorded at all.
    ///
    /// `logger_filters` was failing when the baseline was written and is
    /// failing still, so its verdict has not moved and never will while the gap
    /// is open. What HAS moved is why: the recorded run could not match on
    /// `{badrpc,nodedown}` and this one cannot match on `error`. That is DREAM
    /// behaving differently, and a verdict column has no way to say so -- the
    /// re-run was reported as matching the baseline.
    ///
    /// Both texts are real, from the two `suite.log` files one `corpus regen`
    /// produced, which is also what makes this the honest test: the difference
    /// survives normalisation because it is the engine speaking, where the
    /// pids, the node name and the wrap around it do not.
    #[test]
    fn a_case_that_starts_failing_for_a_new_reason_is_a_run_failure() {
        let recorded = recorded_dream(&parse_suite_log_text(OTP_LOGGER_FILTERS).log);
        let observed = parse_suite_log_text(DREAM_LOGGER_FILTERS).log;

        // The verdict has not moved, so nothing above the reason comparison has
        // anything to report.
        assert_eq!(
            recorded.verdicts.get("logger_filters").map(String::as_str),
            Some("failed"),
        );
        assert_eq!(
            observed.verdicts.get("logger_filters"),
            Some(&Verdict::Failed),
        );

        let diff = diff_against_baseline(&recorded, &observed);
        assert!(diff.regressed.is_empty(), "the verdict did not move");
        assert_eq!(diff.reworded.len(), 1, "{:?}", diff.reworded);
        let report = diff.report(&SuiteId::new("otp", "lib/kernel/test/x_SUITE.erl"));
        assert!(
            report.contains("same verdict, different reason"),
            "{report}"
        );
        // Both answers, so the reader does not have to go and find the run.
        assert!(report.contains("badrpc,nodedown"), "{report}");
        assert!(report.contains("{badmatch,error}"), "{report}");
    }

    /// The same case, failing the same way, under a re-run the harness gave
    /// different identities. Nothing here is DREAM changing, and reporting it
    /// as a regression would make `corpus run` cry wolf on every symmetric
    /// failure in the corpus -- which is most of what the reason table records.
    #[test]
    fn the_same_failure_re_run_still_matches_its_baseline() {
        let recorded = recorded_dream(&parse_suite_log_text(DREAM_LOGGER_FILTERS).log);
        // A second run of the identical failure, wrapped differently and
        // carrying a different pid, because that is what a second run looks
        // like.
        let rerun = parse_suite_log_text(
            "\
=case          logger_env_var_SUITE:logger_filters
=result        failed: {{badmatch,error},[{logger_env_var_SUITE,logger_filters,1,
                             [{file,\"logger_env_var_SUITE.erl\"},{line,343}]},
                         {test_server,ts_tc,3,[{file,\"test_server.erl\"},{line,1799}]}]},
                        [{logger_env_var_SUITE,logger_filters,343},{test_server,ts_tc,1799}]
=elapsed_time  216980
",
        )
        .log;
        assert!(
            diff_against_baseline(&recorded, &rerun).is_empty(),
            "a re-wrapped identical failure is not a change",
        );
    }

    /// Five hundred baselines were recorded before any reason was kept, and the
    /// ExUnit and package runners will never report one. `run` has to keep
    /// verifying all of them: an absent recorded reason means "nobody wrote one
    /// down", never "the reason was empty", and failing on it would take the
    /// whole Elixir and Phoenix corpus red on the strength of a harness
    /// limitation rather than a behaviour change.
    #[test]
    fn a_baseline_that_recorded_no_reason_still_verifies() {
        let observed = parse_suite_log_text(DREAM_LOGGER_FILTERS).log;
        let recorded = RecordedDream {
            verdicts: [("logger_filters".to_owned(), "failed".to_owned())]
                .into_iter()
                .collect(),
            reasons: BTreeMap::new(),
        };
        assert!(diff_against_baseline(&recorded, &observed).is_empty());

        // And the mirror: a recorded reason against a runner that reports none.
        let recorded = recorded_dream(&observed);
        let silent = verdicts(&[("logger_filters", Verdict::Failed)]);
        assert!(diff_against_baseline(&recorded, &silent).is_empty());
    }

    /// What the table holds, and what it deliberately does not. Four fifths of
    /// the corpus passes on both engines, and `ok` is the whole answer for
    /// every one of those cases -- recording a reason per passing case would
    /// grow the corpus several times over in text that decides nothing.
    #[test]
    fn only_a_case_that_did_not_pass_records_a_reason() {
        let log = parse_suite_log_text(
            "\
=case          m_SUITE:passes
=result        ok
=case          m_SUITE:fails
=result        failed: {{badmatch,{error,enoent}},[{m_SUITE,fails,1,[{file,\"m_SUITE.erl\"},{line,7}]}]}
=case          m_SUITE:skips
=result        {skipped,\"no crypto\"}
=elapsed_time  1
",
        )
        .log;
        let recorded: Vec<&str> = comparable_reasons(&log)
            .keys()
            .map(|case| case.as_str())
            .collect();
        // The skip too: a case skipped for a NEW reason is the same blind spot
        // as a case failed for one.
        assert_eq!(recorded, vec!["fails", "skips"]);
    }

    /// The table is written and read by the same module, so what it records has
    /// to survive the trip. A Common Test reason is a printed term, and printed
    /// terms carry quotes and backslashes -- an escape the writer gets wrong
    /// breaks the NEXT re-record rather than the one that wrote it, which is
    /// what makes it expensive.
    #[test]
    fn a_recorded_reason_survives_the_round_trip() {
        let log = parse_suite_log_text(
            "\
=case          m_SUITE:a
=result        failed: {{badmatch,{error,\"a \\\\ backslash and a \\\"quote\\\"\"}},
                        [{m_SUITE,a,1,[{file,\"m_SUITE.erl\"},{line,7}]}]}
=elapsed_time  1
",
        )
        .log;
        let suite = SuiteId::new("otp", "lib/stdlib/test/m_SUITE.erl");
        let rendered = render_baseline(
            &suite,
            &provenance(),
            &verdicts(&[("a", Verdict::Failed)]),
            &log,
            Duration::from_secs(1),
            &[],
            None,
        );
        let parsed = parse_baseline(&rendered, suite.name()).expect("the file it just wrote");
        assert_eq!(parsed.reasons.get("a"), log.reasons.get("a"));
        // WHOLE, not excerpted. This text is compared rather than read, so a
        // cut would quietly decide the comparison: measured over the committed
        // corpus, 107 of 145 divergence excerpts already run past the cut.
        assert!(
            !parsed.reasons["a"].ends_with(" ..."),
            "{}",
            parsed.reasons["a"]
        );
    }

    /// The blind spot this comparison exists to close: two engines that reached
    /// the same not-`ok` verdict for two different reasons were recorded as
    /// agreeing, because nothing ever read either reason.
    #[test]
    fn a_symmetric_failure_for_two_different_reasons_is_a_divergence() {
        let otp = parse_suite_log_text(OTP_LOGGER_FILTERS).log;
        let dream = parse_suite_log_text(DREAM_LOGGER_FILTERS).log;

        // Same verdict on both sides -- which is all the old comparison looked
        // at, and why this row read as agreement.
        assert_eq!(otp.verdicts, dream.verdicts);
        assert_eq!(
            divergent_cases(&otp, &dream),
            vec![&"logger_filters".to_owned()]
        );
    }

    /// The other half, and the one that decides whether the comparison is
    /// usable at all: the same failure, reported by two engines that the
    /// harness gave different pids, different node names, different work
    /// directories and -- because a longer identity moves every line break
    /// after it -- a different wrap. None of that is the engine speaking, and
    /// treating any of it as a difference would file every symmetric failure in
    /// the corpus as divergent.
    #[test]
    fn the_same_failure_under_two_runs_is_not_a_divergence() {
        let cbeam = "\
=case          m_SUITE:a
=result        failed: {{badmatch,{error,{shutdown,<0.232.0>}}},
                        [{m_SUITE,a,1,
                             [{file,\"/home/x/dream-slot-1-disk/corpus-run/m-cbeam/m_SUITE.erl\"},
                              {line,7}]}]}
=elapsed_time  1
";
        let dream = "\
=case          m_SUITE:a
=result        failed: {{badmatch,
                            {error,{shutdown,<0.9.0>}}},
                        [{m_SUITE,a,1,
                             [{file,
                                  \"/home/x/dream-slot-1-disk/corpus-run/m-dream/m_SUITE.erl\"},
                              {line,7}]}]}
=elapsed_time  1
";
        let cbeam = parse_suite_log_text(cbeam).log;
        let dream = parse_suite_log_text(dream).log;
        assert_eq!(
            cbeam.reasons.get("a"),
            dream.reasons.get("a"),
            "only the harness varied"
        );
        assert!(divergent_cases(&cbeam, &dream).is_empty());
    }

    /// A runner that cannot report reasons must not turn every symmetric
    /// failure it records into a divergence. ExUnit's trace line carries no
    /// machine-readable reason, so the Elixir and Phoenix corpora record
    /// verdicts alone, and an absent reason is "this runner cannot say" rather
    /// than "there was no reason".
    #[test]
    fn a_runner_that_reports_no_reason_still_agrees() {
        let otp = verdicts(&[("a", Verdict::Failed), ("b", Verdict::Skipped)]);
        let dream = verdicts(&[("a", Verdict::Failed), ("b", Verdict::Skipped)]);
        assert!(divergent_cases(&otp, &dream).is_empty());
    }

    /// What normalisation must NOT erase. Every quantity the harness varies has
    /// distinctive syntax and is named explicitly; a bare integer is the
    /// engine's answer -- an errno, an expected value, the line a frame names
    /// -- and blanking those would erase the differences this exists to find.
    #[test]
    fn normalisation_keeps_the_answer_and_drops_only_the_harness() {
        // An arity is not a path, however much it looks like one.
        assert_eq!(
            normalise_reason("failed: {undef,[{lists,foo/1,[]}]}"),
            "failed:{undef,[{lists,foo/1,[]}]}"
        );
        // Two different errnos are two different answers.
        assert_ne!(
            normalise_reason("failed: {error,enoent}"),
            normalise_reason("failed: {error,eacces}")
        );
        // As are two different numbers.
        assert_ne!(
            normalise_reason("failed: {badmatch,17}"),
            normalise_reason("failed: {badmatch,18}")
        );
        // A binary is content, not an identity, even though it opens with `<`.
        assert_eq!(
            normalise_reason("failed: {badmatch,<<1,2,3>>}"),
            "failed:{badmatch,<<1,2,3>>}"
        );
        // The identities, and only the identities.
        assert_eq!(
            normalise_reason("skipped: {busy,<0.1.0>,#Ref<0.1.2.3>,#Port<0.5>,#Fun<m.0.99>}"),
            "skipped:{busy,<pid>,#Ref<>,#Port<>,#Fun<>}"
        );
    }

    /// A complete record whose two engines reached different TEST CASES is one
    /// of them having stopped short without saying so, and the check has to see
    /// it. The shape is `ets_SUITE`'s: the oracle ran the suite and DREAM
    /// recorded a two-entry prefix.
    #[test]
    fn a_complete_record_whose_engines_reached_different_cases_is_reported() {
        let suite = SuiteId::new("otp", "lib/stdlib/test/ets_SUITE.erl");
        let otp = verdicts(&[
            ("init_per_suite", Verdict::Ok),
            ("bad_table", Verdict::Ok),
            ("baddelete", Verdict::Ok),
        ]);
        let dream = verdicts(&[("init_per_suite", Verdict::Ok)]);
        let rendered = render_baseline(
            &suite,
            &provenance(),
            &otp,
            &dream,
            Duration::from_secs(300),
            &[],
            None,
        );

        let report = engine_case_asymmetry(&rendered, &suite)
            .expect("a well-formed baseline parses")
            .expect("the two engines did not reach the same cases");
        assert!(report.contains("bad_table"), "{report}");
    }

    /// The false positive that would make the check unusable, and the reason it
    /// counts test cases rather than every key.
    ///
    /// This is `net_SUITE` reduced: DREAM's `init_per_suite` is SKIPPED, so
    /// Common Test auto-skips the suite whole and never enters a group, and so
    /// writes no `init_per_group` at all -- while the oracle, which got in,
    /// writes one. Both engines reached the same test cases and both runs
    /// FINISHED. Counting Common Test's own fixtures would call that
    /// truncated.
    #[test]
    fn a_group_the_oracle_alone_entered_is_not_a_truncated_run() {
        let suite = SuiteId::new("otp", "lib/kernel/test/net_SUITE.erl");
        let otp = verdicts(&[
            ("init_per_suite", Verdict::Ok),
            ("init_per_group", Verdict::Ok),
            ("end_per_group", Verdict::Ok),
            ("api_b_gethostname", Verdict::Ok),
        ]);
        let dream = verdicts(&[
            ("init_per_suite", Verdict::Skipped),
            ("api_b_gethostname", Verdict::Skipped),
        ]);
        let rendered = render_baseline(
            &suite,
            &provenance(),
            &otp,
            &dream,
            Duration::from_secs(300),
            &[],
            None,
        );

        assert_eq!(
            engine_case_asymmetry(&rendered, &suite).expect("parses"),
            None,
            "a suite skipped at init_per_suite enters no group, and that is not truncation"
        );
    }

    /// A record that already says it did not finish is not asked again. The
    /// `[incomplete]` table is the honest answer, and re-reporting it would
    /// make the check fire on every partial record in the corpus.
    #[test]
    fn a_partial_record_is_not_reported_as_asymmetric() {
        let suite = SuiteId::new("otp", "lib/stdlib/test/ets_SUITE.erl");
        let otp = verdicts(&[("a", Verdict::Ok), ("b", Verdict::Ok)]);
        let dream = verdicts(&[("a", Verdict::Ok)]);
        let rendered = render_baseline(
            &suite,
            &provenance(),
            &otp,
            &dream,
            Duration::from_secs(300),
            &[Abort::new(Engine::Dream, AbortReason::Truncated, "stopped")],
            None,
        );

        assert_eq!(
            engine_case_asymmetry(&rendered, &suite).expect("parses"),
            None
        );
    }

    /// A log with nothing in it is unfinished, not finished. The `find` that
    /// looks for the last non-blank line returns nothing here, and defaulting
    /// that to "finished" would make an empty log the safest-looking one in the
    /// corpus.
    #[test]
    fn an_empty_log_is_not_a_finished_run() {
        assert!(unfinished_tail("").is_some());
        assert!(unfinished_tail("\n\n   \n").is_some());
    }

    /// Gate A reads the driver's own classification back. A finished run says
    /// so and carries its tally; anything else is reported with the term
    /// Common Test actually returned, because "what did it say instead" is the
    /// first question a partial record has to answer.
    #[test]
    fn the_driver_reports_whether_common_test_finished() {
        assert_eq!(driver_verdict(b"ct_result|complete|{4,0,{1,0}}\n"), None);

        // Verbatim from a real run whose controller was killed under it:
        // `ct:run_test/1` returned a bare atom and the escript still exited 0.
        let killed = driver_verdict(b"ct_util_server got EXIT\nct_result|incomplete|killed\n")
            .expect("a run Common Test did not finish");
        assert!(killed.contains("killed"), "{killed}");

        // No sentinel at all: the emulator stopped before `ct:run_test/1`
        // returned, which an upstream suite can do to itself with `init:stop/0`.
        let silent = driver_verdict(b"Testing foo_SUITE: Starting test, 3 test cases\n")
            .expect("a driver that never reported");
        assert!(silent.contains("ct_result|"), "{silent}");
    }

    /// The driver must not be able to hang after it has already reported.
    ///
    /// Gate A and Gate B stop an UNFINISHED run being recorded as complete.
    /// This is the other direction: `gen_tcp_misc_SUITE` printed its tally on
    /// the ORACLE side and then sat in `halt/1`'s flush -- which defaults to
    /// `flush_timeout` `infinity` (`erts/preloaded/src/erlang.erl`) -- until
    /// the harness killed it at the run ceiling, turning a completed 89-case
    /// run into a partial record for both engines.
    ///
    /// Asserted on the source because that is where the regression would be: a
    /// later edit to [`DRIVER`] that reaches for the reflexive `halt(0)` costs
    /// a whole suite and nothing else would notice. Both engines accept the
    /// bounded form and exit zero on it.
    #[test]
    fn the_driver_halts_on_a_bounded_flush() {
        assert!(
            DRIVER.contains("erlang:halt(0, [{flush_timeout, 30000}])"),
            "the driver must bound its flush, or a suite that leaves a port \
             open outlives everything it reported"
        );
        let code: String = DRIVER
            .lines()
            .filter(|line| !line.trim_start().starts_with("%%"))
            .collect();
        assert!(
            !code.contains("halt(0)."),
            "an unbounded `halt(0)` flushes forever by default"
        );
    }

    #[test]
    fn stem_drops_the_suite_extension() {
        assert_eq!(
            SuiteId::new("otp", "lib/stdlib/test/lists_SUITE.erl").stem(),
            "lists_SUITE"
        );
        assert_eq!(
            SuiteId::new("elixir", "lib/elixir/test/elixir/atom_test.exs").stem(),
            "atom_test"
        );
    }
}
