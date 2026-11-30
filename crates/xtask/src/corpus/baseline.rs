//! Baseline files: comparing a run to the recorded verdicts, and parsing, rendering, and writing the recorded TOML.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use crate::otp_matrix::OtpMatrix;

use super::harvest::{SuiteLog, comparable_reasons, reason_excerpt};
use super::inventory::suite_classification;
use super::run::{Engine, engine_label};
use super::{Abort, SuiteId, Verdict, toml_key, toml_multiline};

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
pub(super) struct BaselineDiff {
    pub(super) regressed: Vec<String>,
    improved: Vec<String>,
    appeared: Vec<String>,
    vanished: Vec<String>,
    /// Same verdict, new words. The category a verdict-only comparison could
    /// not express, and the one that covers every case both engines fail.
    pub(super) reworded: Vec<String>,
}

impl BaselineDiff {
    pub(super) fn is_empty(&self) -> bool {
        self.regressed.is_empty()
            && self.improved.is_empty()
            && self.appeared.is_empty()
            && self.vanished.is_empty()
            && self.reworded.is_empty()
    }

    pub(super) fn report(&self, suite: &SuiteId) -> String {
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

pub(crate) fn diff_against_baseline(recorded: &RecordedDream, observed: &SuiteLog) -> BaselineDiff {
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
pub(crate) struct RecordedDream {
    /// One verdict per case, which is what a re-run is checked against first.
    pub(super) verdicts: BTreeMap<String, String>,
    /// The normalised reason for the cases that did not pass, where the runner
    /// could say. Empty for a baseline recorded before reasons were kept, and
    /// for every ExUnit and package baseline.
    pub(super) reasons: BTreeMap<String, String>,
}

/// The `[[suite]]` entry named `name` in a parsed baseline.
pub(crate) fn suite_entry<'a>(baseline: &'a toml::Value, name: &str) -> Option<&'a toml::Value> {
    baseline
        .get("suite")
        .and_then(toml::Value::as_array)?
        .iter()
        .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(name))
}

/// Recorded DREAM verdicts and reasons for one suite.
pub(crate) fn parse_baseline(text: &str, suite: &str) -> Result<RecordedDream, String> {
    let value: toml::Value = toml::from_str(text).map_err(|e| format!("parsing baseline: {e}"))?;
    let entry = suite_entry(&value, suite)
        .ok_or_else(|| format!("baseline has no [[suite]] entry for {suite}"))?;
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
pub(crate) struct BaselineProvenance {
    pub(super) corpus_repo: String,
    pub(super) corpus_tag: String,
    pub(super) corpus_commit: String,
    pub(super) otp_version: String,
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
pub(crate) fn divergent_cases<'a>(otp: &'a SuiteLog, dream: &'a SuiteLog) -> Vec<&'a String> {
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
pub(crate) fn render_baseline(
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
pub(crate) struct IncompleteRecord {
    pub(super) classification: String,
    pub(super) note: String,
    /// One row per engine that stopped: engine label, reason, cases recovered.
    pub(super) aborts: Vec<(String, String, usize)>,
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
pub(crate) fn incomplete_record(text: &str) -> Option<IncompleteRecord> {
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
pub(crate) fn partial_record_summary(
    root: &Path,
    suite: &SuiteId,
) -> Result<Option<String>, String> {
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

/// Cases with more than one `[[suite.divergence]]` row.
///
/// `retained_classifications` keys by case, so a second row would silently
/// replace the first and the gate would read only one of two classifications.
pub(crate) fn duplicate_divergences(text: &str) -> Vec<String> {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    let rows = value
        .get("suite")
        .and_then(toml::Value::as_array)
        .and_then(|suites| suites.first())
        .and_then(|entry| entry.get("divergence"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten();
    for case in rows.filter_map(|row| row.get("case")?.as_str()) {
        if !seen.insert(case) {
            duplicates.insert(case.to_owned());
        }
    }
    duplicates.into_iter().collect()
}

/// Cases whose recorded `otp` and `dream` verdicts differ but that have no
/// `[[suite.divergence]]` row.
///
/// The writer emits a row for every differing case, so a gap can only come from
/// an edit by hand. The classification gate reads rows, and a missing row gives
/// it nothing to flag.
pub(crate) fn unrecorded_divergences(text: &str) -> Vec<String> {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return Vec::new();
    };
    let Some(entry) = value
        .get("suite")
        .and_then(toml::Value::as_array)
        .and_then(|suites| suites.first())
    else {
        return Vec::new();
    };
    let table = |key: &str| {
        entry
            .get(key)
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default()
    };
    let (otp, dream) = (table("otp"), table("dream"));
    let recorded = retained_classifications(text);
    otp.keys()
        .chain(dream.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|case| otp.get(*case) != dream.get(*case) && !recorded.contains_key(*case))
        .cloned()
        .collect()
}

/// Existing `case -> (classification, note)` pairs from a baseline file.
pub(crate) fn retained_classifications(text: &str) -> BTreeMap<String, (String, String)> {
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
