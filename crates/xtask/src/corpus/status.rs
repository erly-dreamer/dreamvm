//! Generated status documents: per-suite status, rendering, and the --check staleness gate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::workspace::workspace_root;

use super::baseline::{IncompleteRecord, incomplete_record, suite_entry};
use super::inventory::candidate_suites;
use super::{SuiteId, baselined_suites};

// ---------------------------------------------------------------------------
// Generated status documents
// ---------------------------------------------------------------------------

/// Each corpus has a status page here. Larger corpora keep their suite
/// details in a subdirectory named for the corpus.
const STATUS_DIR: &str = "docs/reference/conformance";
const PAGINATED_CORPORA: [&str; 2] = ["otp", "elixir"];

/// One suite's contribution to a status page.
pub(crate) struct SuiteStatus {
    pub(super) name: String,
    /// The suite's path inside its corpus -- printed alongside the name so a
    /// repeated basename is still identifiable on the page.
    pub(super) path: String,
    pub(super) cases: usize,
    pub(super) agreeing: usize,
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
    pub(super) unknown: usize,
    pub(super) divergences: Vec<(String, String, String)>,
    /// `Some` when the recorded run did not finish.
    ///
    /// A partial record cannot report agreement for the same reason a skipped
    /// case cannot: nothing was measured end to end, so there is no result to
    /// stand behind. Every case it recovered is counted as Unknown, and the page
    /// names the suite in its own section rather than letting a truncated run
    /// sit in the table looking like a small one.
    pub(super) incomplete: Option<IncompleteRecord>,
}

/// `cargo xtask corpus-status [--check]` regenerates the conformance status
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
/// something a reader has to notice. Generated pages without any remaining
/// baselines are stale too. Regeneration prunes them within its scope.
/// A page without its generated header is never rewritten or deleted.
pub(crate) fn cmd_corpus_status(check: bool, only: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    // Coverage belongs on the page, not only behind a command. The count of
    // suites WITHOUT a baseline is the number most easily lost track of, and a
    // page that reports only what has been run overstates what is known.
    let candidates = candidate_suites(&root)?;
    let mut by_project: BTreeMap<String, Vec<SuiteStatus>> = BTreeMap::new();
    for suite in baselined_suites(&root)? {
        let status = read_suite_status(&root, &suite)?;
        by_project
            .entry(suite.corpus.clone())
            .or_default()
            .push(status);
    }

    // `--check` deliberately ignores the filter: the integrity tier asks
    // whether ANY page has drifted, and a narrowed check that passes says
    // nothing about the pages it skipped.
    let mut pages: BTreeMap<String, String> = BTreeMap::new();
    for (project, mut suites) in by_project {
        if !check && only.is_some_and(|wanted| wanted != project) {
            continue;
        }
        suites.sort_by(|a, b| a.path.cmp(&b.path));
        // A corpus with committed baselines but no inventory is one whose
        // source could not be listed. Rendering it as zero candidates would
        // publish a coverage number nobody measured.
        let available = candidates.get(&project).map(Vec::len).ok_or_else(|| {
            format!(
                "corpus {project} has committed baselines but no suite inventory; its source \
                 could not be materialized"
            )
        })?;
        pages.extend(render_status_pages(&project, &suites, available));
    }

    // A filter that names no corpus is a typo, and silently doing nothing is
    // the worst answer to one: the caller believes a page was regenerated.
    if let Some(wanted) = only
        && !check
        && pages.is_empty()
    {
        return Err(format!(
            "no corpus named {wanted:?} has a baseline; pass one of the corpora under \
             crates/dreamvm-cli/tests/oracles/corpus/, or no argument to regenerate every page"
        ));
    }

    let stale = publish_status_pages(&root.join(STATUS_DIR), &pages, check, only)?;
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
        .map(|(path, fix)| format!("{path}\n      {fix}"))
        .collect();
    Err(format!(
        "generated corpus status pages are stale:\n  {}",
        fixes.join("\n  ")
    ))
}

/// The header line every generated page for `project` opens with, after its
/// title and a blank line.
fn generated_header(project: &str) -> String {
    format!("**Generated by `cargo xtask corpus-status {project}`: do not edit.**")
}

/// Whether `text` is this command's page for `project`: its third line, the
/// one after the title and a blank line, starts with that project's generated
/// header. A hand-written page in the same directory, even one that quotes
/// the header somewhere, is never rewritten or deleted.
fn is_generated_page(text: &str, project: &str) -> bool {
    text.lines()
        .nth(2)
        .is_some_and(|line| line.starts_with(&generated_header(project)))
}

/// Bring the generated pages under `dir` in line with `pages` (relative stem
/// to rendered text), or with `check` only report what differs.
///
/// Returns each stale page with a command that fixes it. An existing page
/// without the generated header is an error at any filename in `pages`.
pub(super) fn publish_status_pages(
    dir: &Path,
    pages: &BTreeMap<String, String>,
    check: bool,
    only: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let mut stale = Vec::new();
    for (stem, rendered) in pages {
        let project = stem.split_once('/').map_or(stem.as_str(), |(p, _)| p);
        let path = dir.join(format!("{stem}.md"));
        let current = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("reading {}: {e}", path.display())),
        };
        if current.as_ref() == Some(rendered) {
            continue;
        }
        if let Some(current) = &current
            && !is_generated_page(current, project)
        {
            return Err(format!(
                "{} is not a generated page (it lacks the `cargo xtask corpus-status \
                 {project}` header); move it before regenerating",
                path.display()
            ));
        }
        if check {
            stale.push((
                path.display().to_string(),
                format!("cargo xtask corpus-status {project}"),
            ));
        } else {
            let parent = path.parent().expect("page path has a parent");
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
            std::fs::write(&path, rendered)
                .map_err(|e| format!("writing {}: {e}", path.display()))?;
            eprintln!("corpus status: wrote {}", path.display());
        }
    }
    if check || only.is_none() {
        prune_orphaned_pages(dir, None, pages, check, &mut stale)?;
    }
    for project in PAGINATED_CORPORA {
        if check || only.is_none_or(|wanted| wanted == project) {
            prune_orphaned_pages(&dir.join(project), Some(project), pages, check, &mut stale)?;
        }
    }
    Ok(stale)
}

fn prune_orphaned_pages(
    dir: &Path,
    project: Option<&str>,
    pages: &BTreeMap<String, String>,
    check: bool,
    stale: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("reading {}: {e}", dir.display())),
    };
    let mut orphans = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "md")
            || !entry
                .file_type()
                .map_err(|e| format!("reading {}: {e}", path.display()))?
                .is_file()
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let key = project.map_or_else(|| stem.to_owned(), |p| format!("{p}/{stem}"));
        if pages.contains_key(&key) {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        if is_generated_page(&text, project.unwrap_or(stem)) {
            orphans.push(path);
        }
    }
    orphans.sort();
    for path in orphans {
        if check {
            stale.push((
                path.display().to_string(),
                "cargo xtask corpus-status   (this removes the page without baselines)".to_owned(),
            ));
        } else {
            std::fs::remove_file(&path).map_err(|e| format!("removing {}: {e}", path.display()))?;
            eprintln!(
                "corpus status: removed {} (no baselines remain for this page)",
                path.display()
            );
        }
    }
    Ok(())
}

fn read_suite_status(root: &Path, suite: &SuiteId) -> Result<SuiteStatus, String> {
    let path = suite.baseline_path(root);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    suite_status(&text, suite).map_err(|e| format!("{}: {e}", path.display()))
}

/// One suite's row on the status page, computed from its baseline text alone.
pub(crate) fn suite_status(text: &str, suite: &SuiteId) -> Result<SuiteStatus, String> {
    let parsed: toml::Value = toml::from_str(text).map_err(|e| format!("parsing: {e}"))?;
    let entry =
        suite_entry(&parsed, suite.name()).ok_or_else(|| format!("no entry for {suite}"))?;
    let verdicts = |key: &str| {
        entry
            .get(key)
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default()
    };
    let (otp_v, dream_v) = (verdicts("otp"), verdicts("dream"));
    // The universe of cases is the union of both engines' names, the same one
    // the divergences are derived over. Counting only DREAM's would drop a case
    // the oracle ran and DREAM never reported, while its divergence row stayed.
    let cases = otp_v
        .keys()
        .chain(dream_v.keys())
        .collect::<BTreeSet<_>>()
        .len();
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

fn corpus_label(project: &str) -> &str {
    match project {
        "otp" => "Erlang/OTP",
        "elixir" => "Elixir",
        "gleam" => "Gleam",
        other => other,
    }
}

pub(super) fn render_status_pages(
    project: &str,
    suites: &[SuiteStatus],
    available: usize,
) -> BTreeMap<String, String> {
    if !PAGINATED_CORPORA.contains(&project) {
        return [(
            project.to_owned(),
            render_status(project, suites, available),
        )]
        .into();
    }

    let mut groups: BTreeMap<&str, Vec<&SuiteStatus>> = BTreeMap::new();
    for suite in suites {
        // Both toolchains put applications under lib/<app>. OTP also has
        // suites outside lib, such as erts/emulator/test and erts/test.
        let path = suite.path.strip_prefix("lib/").unwrap_or(&suite.path);
        let group = path.split_once('/').map_or("other", |(group, _)| group);
        groups.entry(group).or_default().push(suite);
    }

    let label = corpus_label(project);
    let cases: usize = suites.iter().map(|s| s.cases).sum();
    let agreeing: usize = suites.iter().map(|s| s.agreeing).sum();
    let unknown: usize = suites.iter().map(|s| s.unknown).sum();
    let compared = cases.saturating_sub(unknown);
    let partial = suites.iter().filter(|s| s.incomplete.is_some()).count();
    let mut summary = format!(
        "# {label} conformance status\n\n{}\n\n\
         DREAM and C BEAM run the same upstream suites. The agreement rate measures the\n\
         share of compared cases where their recorded outcomes match, including matching\n\
         failures. The Unknown column includes cases skipped by the upstream engine and\n\
         cases from runs that did not finish. Choose an application or group for suite\n\
         results, partial records, and classified divergences.\n\n\
         **Coverage:** {} of {available} suites have records ({partial} partial).\n\n\
         **Totals:** {cases} cases, {compared} compared, {agreeing} agreeing, \
         {} divergent, {unknown} unknown.\n\n\
         | Application or group | Suites | Partial | Cases | Compared | Agreeing | Divergent | Unknown | Agreement rate |\n\
         |---|---:|---:|---:|---:|---:|---:|---:|---:|\n",
        generated_header(project),
        suites.len(),
        compared.saturating_sub(agreeing),
    );
    let mut pages = BTreeMap::new();
    for (group, suites) in groups {
        let stem = format!("{project}/{group}");
        let cases: usize = suites.iter().map(|s| s.cases).sum();
        let agreeing: usize = suites.iter().map(|s| s.agreeing).sum();
        let unknown: usize = suites.iter().map(|s| s.unknown).sum();
        let compared = cases.saturating_sub(unknown);
        let partial = suites.iter().filter(|s| s.incomplete.is_some()).count();
        let rate = if compared == 0 {
            "n/a".to_owned()
        } else {
            format!("{:.1}%", 100.0 * agreeing as f64 / compared as f64)
        };
        summary.push_str(&format!(
            "| [`{group}`]({stem}.md) | {} | {partial} | {cases} | {compared} | \
             {agreeing} | {} | {unknown} | {rate} |\n",
            suites.len(),
            compared.saturating_sub(agreeing),
        ));

        let mut detail = format!(
            "# {label} conformance for `{group}`\n\n{}\n\n\
             See the [{label} conformance dashboard](../{project}.md) for overall coverage\n\
             and how to read the counts.\n\n",
            generated_header(project),
        );
        append_suite_table(&mut detail, &suites);
        append_suite_details(&mut detail, &suites, "../..");
        if detail.ends_with("\n\n") {
            detail.pop();
        }
        pages.insert(stem, detail);
    }

    pages.insert(project.to_owned(), summary);
    pages
}

pub(crate) fn render_status(project: &str, suites: &[SuiteStatus], available: usize) -> String {
    let label = corpus_label(project);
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
    let partial = suites.iter().filter(|s| s.incomplete.is_some()).count();

    let mut out = String::new();
    out.push_str(&format!("# {label} conformance status\n\n"));
    // The command that regenerates THIS page, not the one that regenerates
    // every page. A reader who has just seen this file go stale wants the
    // narrowest thing that fixes it, and the whole-tier command re-reads every
    // baseline in the repo to rewrite one file. Note the hyphen: `corpus
    // status` with a space is a different (and unrecognised) subcommand.
    out.push_str(&format!(
        "{} The source of \
         truth is the\nper-case baselines under \
         `crates/dreamvm-cli/tests/oracles/corpus/{project}/`, and the integrity\ntier fails \
         when this page drifts from them.\n\n",
        generated_header(project)
    ));
    out.push_str(&format!(
        "Each suite below is {label}'s **own** test suite, run unmodified on both C BEAM and\n\
         DREAM. A case only appears as a divergence when the two engines *disagree*: a case\n\
         that fails on both is not listed when the verdicts match and the engines either gave\n\
         the same failure reason or did not both report one (the ExUnit runners keep\n\
         verdicts only, so for them matching verdicts is the whole comparison).\n\n\
         A case the upstream engine *skipped* is **Unknown**, not agreement. The oracle\n\
         is the reference, so when it skips there is nothing to compare against and\n\
         DREAM's behaviour there cannot be called right or wrong, even if DREAM ran the\n\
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
             and not a defect on its own, but not coverage either. A skip is only free when \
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
    if partial > 0 {
        out.push_str(&format!(
            "**{partial} of those entries are partial record(s): the suite has a file, but the run \
             behind it aborted.** Coverage counts them because a suite DREAM cannot finish is \
             data about the suite and belongs in the corpus. Nothing else does: they report no \
             agreement, no divergence, and `cargo xtask corpus run` will not compare against \
             them.\n\n"
        ));
    }

    let suites: Vec<&SuiteStatus> = suites.iter().collect();
    append_suite_table(&mut out, &suites);
    append_suite_details(&mut out, &suites, "..");
    out
}

fn append_suite_table(out: &mut String, suites: &[&SuiteStatus]) {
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
}

fn append_suite_details(out: &mut String, suites: &[&SuiteStatus], reference_dir: &str) {
    if suites.iter().any(|suite| suite.incomplete.is_some()) {
        out.push_str("\n## Suites that did not finish\n\n");
        out.push_str(
            "An engine stopped part way through each of these, so the suite has a partial\n\
             record instead of a baseline. The cases it reached are kept in the file because\n\
             they are real measurements, but the run measured nothing end to end: none of it\n\
             is counted as agreement anywhere on this page. The abort itself carries a\n\
             register classification, exactly as a divergence does.\n\n",
        );
        for suite in suites {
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
            // spells an em-dash `--`; normalize to pure 7-bit ASCII for
            // `check-doc-style`.
            out.push_str(&sanitize_rendered_note(&incomplete.note));
            out.push('\n');
        }
    }

    out.push_str("\n## Divergences\n\n");
    out.push_str(&format!(
        "Classified with the [parity register]({reference_dir}/otp-parity-gaps.md)'s taxonomy. **ADDRESS** is a\n\
         gap to close; **DEFERRED** has a verified external constraint; **OUT-OF-DOMAIN** is a\n\
         durable boundary; an **Intentional deviation** is a deliberate difference; **VERIFY**\n\
         still needs proof either way.\n\n",
    ));
    if suites.iter().all(|s| s.divergences.is_empty()) {
        out.push_str("None.\n");
        return;
    }
    for suite in suites {
        if suite.divergences.is_empty() {
            continue;
        }
        out.push_str(&format!("### `{}`\n\n`{}`\n\n", suite.name, suite.path));
        for (case, classification, note) in &suite.divergences {
            out.push_str(&format!("- **`{case}`** - {classification}."));
            // Baseline notes are written in the Rust/TOML house style, which
            // spells an em-dash `--`. This page is markdown and is checked by
            // `check-doc-style`, so normalize to pure 7-bit ASCII on the way
            // out rather than constraining how the notes are written.
            let note = sanitize_rendered_note(note);
            if !note.is_empty() {
                out.push(' ');
                out.push_str(&note);
            }
            out.push('\n');
        }
        out.push('\n');
    }
}

/// Normalize a rendered baseline note to pure 7-bit ASCII without prose `--`
/// separators so generated conformance pages satisfy `check-doc-style`.
fn sanitize_rendered_note(note: &str) -> String {
    let replaced = note
        .trim()
        .replace(" -- ", " - ")
        .replace('\u{2014}', "-")
        .replace("\u{2514}\u{2500}", "+-");
    let mut out = String::with_capacity(replaced.len());
    for ch in replaced.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            out.push_str(&format!("\\u{{{:04X}}}", ch as u32));
        }
    }
    out
}
