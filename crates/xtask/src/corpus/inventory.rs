//! Corpus inventory: which suites exist upstream, their classification taxonomy, and the coverage check.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use crate::otp_matrix::OtpMatrix;
use crate::workspace::workspace_root;

use super::baseline::{
    duplicate_divergences, incomplete_record, partial_record_summary, retained_classifications,
    suite_entry, unrecorded_divergences,
};
use super::harvest::is_ct_fixture;
use super::{SuiteId, baselined_suites};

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

pub(crate) fn candidate_suites(root: &Path) -> Result<BTreeMap<String, Vec<SuiteId>>, String> {
    discover_suites(root, false, None)
}

/// The corpus a qualified `<corpus>/<path>` argument names, when its first
/// component is a toolchain corpus or a baselined package.
pub(crate) fn named_corpus<'a>(root: &Path, arg: &'a str) -> Result<Option<&'a str>, String> {
    let Some((first, _)) = arg.split_once('/') else {
        return Ok(None);
    };
    let toolchain = OtpMatrix::load(root)?
        .corpora
        .iter()
        .any(|corpus| corpus.name == first);
    let package = || -> Result<bool, String> {
        Ok(crate::ecosystem::load(root)?
            .iter()
            .any(|package| package.tier == "baselined" && package.name == first))
    };
    Ok((toolchain || package()?).then_some(first))
}

/// Every suite in every corpus, or only in `scope` when one is named.
pub(crate) fn discover_suites(
    root: &Path,
    include_unbaselined_compiler: bool,
    scope: Option<&str>,
) -> Result<BTreeMap<String, Vec<SuiteId>>, String> {
    let in_scope = |name: &str| scope.is_none_or(|wanted| wanted == name);
    let matrix = OtpMatrix::load(root)?;
    let mut found: BTreeMap<String, Vec<SuiteId>> = BTreeMap::new();
    for corpus in matrix
        .corpora
        .iter()
        .filter(|corpus| in_scope(&corpus.name))
    {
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
        // lib/compiler/test is in the pinned corpus paths for gradual qualification.
        // Until a compiler suite has a committed baseline, it is not counted as an
        // active coverage candidate.
        if !include_unbaselined_compiler {
            paths.retain(|path| {
                !path.starts_with("lib/compiler/test")
                    || SuiteId::new(&corpus.name, path)
                        .baseline_path(root)
                        .is_file()
            });
        }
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
        .filter(|package| package.tier == "baselined" && in_scope(&package.name))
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
    // A directory that cannot be listed is an error, not an empty one: the
    // inventory it feeds is published as coverage.
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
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
pub(crate) fn suite_classification(text: &str) -> Option<(String, String)> {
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
        if let Some(case) = duplicate_divergences(&text).first() {
            return Err(format!(
                "{}: more than one divergence row for {case:?}; keep one, with its classification",
                suite.qualified()
            ));
        }
        for case in unrecorded_divergences(&text) {
            unclassified.push((suite.qualified(), case));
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
pub(crate) fn engine_case_asymmetry(text: &str, suite: &SuiteId) -> Result<Option<String>, String> {
    if incomplete_record(text).is_some() || suite_classification(text).is_some() {
        return Ok(None);
    }
    let parsed: toml::Value =
        toml::from_str(text).map_err(|e| format!("{}: parsing: {e}", suite.qualified()))?;
    let Some(entry) = suite_entry(&parsed, suite.name()) else {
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
