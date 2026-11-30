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

mod baseline;

mod status;

mod inventory;

mod run_all;

mod harvest;

mod run;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::workspace::workspace_root;

pub(crate) use baseline::write_baseline;
use baseline::{compare_to_baseline, partial_record_summary};
pub(crate) use harvest::SuiteLog;
pub(crate) use inventory::{cmd_check_corpus_classification, cmd_corpus_coverage};
pub(crate) use run::{Engine, dream_binary, run_recorded_package_tests};
use run::{dispatch, engine_label};
pub(crate) use run_all::{cmd_corpus_regen_all, cmd_corpus_run_all};
pub(crate) use status::cmd_corpus_status;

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
    // A qualified name already says which corpus it is in, so only that
    // corpus is searched; an unrelated corpus that cannot be listed is not
    // this suite's problem.
    let scope = inventory::named_corpus(root, arg)?;
    let mut matched: Vec<SuiteId> = Vec::new();
    for include_unbaselined_compiler in [false, true] {
        let candidates = inventory::discover_suites(root, include_unbaselined_compiler, scope)?;
        for ids in candidates.values() {
            for id in ids {
                if arg == id.qualified() || arg == id.path || arg == id.name() || arg == id.stem() {
                    matched.push(id.clone());
                }
            }
        }
        if !matched.is_empty() {
            break;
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
        let suite = SuiteId::new(corpus, suite_path);
        // The file must sit where its own identity says: every other command
        // reopens a suite by that conventional path, so a file anywhere else
        // is read here and then missed there.
        let canonical = suite.baseline_path(root);
        if canonical != path {
            return Err(format!(
                "{} declares {suite}, whose baseline belongs at {}; move it or re-record it \
                 with `cargo xtask corpus regen {suite}`",
                path.display(),
                canonical.display()
            ));
        }
        suites.push(suite);
    }
    suites.sort();
    if let Some(pair) = suites.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(format!("more than one baseline declares {}", pair[0]));
    }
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
pub(crate) enum AbortReason {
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
            // rediscover that there is nothing to compare against. It is an
            // error, not a notice: a verification that compared nothing must
            // not exit as if it had passed.
            if let Some(summary) = partial_record_summary(&root, &suite)? {
                return Err(format!(
                    "corpus: verified nothing; {suite} has only a PARTIAL record ({summary}). \
                     Fix the abort and re-record with `cargo xtask corpus regen {suite}`."
                ));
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
            // The first-record ceiling, except that an Elixir suite already
            // recorded whole is expected back in a fraction of it: twice its
            // budget, so a suite that used to take a minute and now hangs is a
            // timeout to record, not 45 minutes to sit through. A partial
            // record's budget is derived from a timeout, so it never feeds back.
            let ceiling = match recorded_budget(&root, &suite)? {
                Some(budget)
                    if suite.corpus == "elixir"
                        && partial_record_summary(&root, &suite)?.is_none() =>
                {
                    (budget * 2).min(UNBUDGETED_CEILING)
                }
                _ => UNBUDGETED_CEILING,
            };
            let otp = dispatch(&root, &suite, Engine::CBeam, ceiling)?;
            let dream = dispatch(&root, &suite, Engine::Dream, ceiling)?;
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
pub(crate) fn corpus_run_dir(root: &Path) -> PathBuf {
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

/// A TOML basic-string key for a case name.
///
/// Case names are arbitrary text, and ExUnit's contain quotes verbatim:
/// `test parse/1 works with "file" scheme`. Wrapping such a name in quotes
/// without escaping produces a file that will not parse, which takes out every
/// command that reads baselines -- coverage, status, the run itself.
///
/// Control characters are escaped as well: a carriage return inside a title
/// (`IO.read :line with \r\n`) is a raw byte TOML refuses in a basic string.
pub(crate) fn toml_key(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('"');
    for ch in name.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            control if control.is_control() => {
                out.push_str(&format!("\\u{:04X}", control as u32));
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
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
pub(crate) fn toml_multiline(body: &str) -> String {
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

#[cfg(test)]
mod tests;
