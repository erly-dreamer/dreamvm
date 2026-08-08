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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::oracle::workspace_root;
use crate::otp_matrix::OtpMatrix;

/// Where the committed per-case baseline lives.
const BASELINE: &str = "crates/dreamvm-cli/tests/oracles/otp_corpus_baseline.toml";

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

pub(crate) fn cmd_corpus(action: Option<&str>, suite: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    match action {
        Some("run") => {
            let suite = suite.ok_or("usage: cargo xtask corpus run <suite>")?;
            let observed = run_suite(&root, suite, Engine::Dream)?;
            compare_to_baseline(&root, suite, &observed)
        }
        Some("regen") => {
            let suite = suite.ok_or("usage: cargo xtask corpus regen <suite>")?;
            let otp = run_suite(&root, suite, Engine::CBeam)?;
            let dream = run_suite(&root, suite, Engine::Dream)?;
            write_baseline(&root, suite, &otp, &dream)
        }
        _ => Err("usage: cargo xtask corpus <run|regen> <suite>".to_owned()),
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
    suite: &str,
    engine: Engine,
) -> Result<BTreeMap<String, Verdict>, String> {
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

    let work = root
        .join("target")
        .join("corpus-run")
        .join(format!("{suite}-{}", engine_label(engine)));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("logs"))
        .map_err(|e| format!("creating {}: {e}", work.display()))?;

    // Copy the suite plus its sibling helpers and data directory: OTP suites
    // reference `_data` through `data_dir`, and several call helper modules
    // that live beside them.
    let suite_dir = locate_suite(&corpus, suite)?;
    copy_suite_inputs(&suite_dir, suite, &work)?;
    // `ts_install_cth` is OTP's own test-framework hook, declared by most
    // suites in `suite/0`. Without it CT refuses to start the suite at all.
    let ts_hook = corpus.join("lib/common_test/test_server/ts_install_cth.erl");
    if ts_hook.is_file() {
        copy_into(&ts_hook, &work)?;
    }

    let erlc = otp.executable("erlc").map_err(|e| e.to_string())?;
    for source in sorted_erl_sources(&work)? {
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
    let output = command
        .arg(&work)
        .arg(suite)
        .arg(work.join("logs"))
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .current_dir(&work)
        .output()
        .map_err(|e| format!("running {suite} under {}: {e}", engine_label(engine)))?;
    if !output.status.success() {
        return Err(format!(
            "{suite} under {} exited {:?}:\n{}",
            engine_label(engine),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    parse_suite_log(&work.join("logs"))
}

/// Read per-case verdicts out of CT's own `suite.log`.
///
/// CT writes `=case` / `=result` pairs in order; the log is the authority for
/// what actually ran, which matters because a case can disappear (never
/// started) rather than fail.
fn parse_suite_log(logdir: &Path) -> Result<BTreeMap<String, Verdict>, String> {
    let log =
        find_suite_log(logdir).ok_or_else(|| format!("no suite.log under {}", logdir.display()))?;
    let text =
        std::fs::read_to_string(&log).map_err(|e| format!("reading {}: {e}", log.display()))?;
    let mut verdicts = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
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
            verdicts.insert(case, Verdict::parse(rest));
        }
    }
    if verdicts.is_empty() {
        return Err(format!("{} recorded no test cases", log.display()));
    }
    Ok(verdicts)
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

fn compare_to_baseline(
    root: &Path,
    suite: &str,
    observed: &BTreeMap<String, Verdict>,
) -> Result<(), String> {
    let path = root.join(BASELINE);
    let text = std::fs::read_to_string(&path).map_err(|_| {
        format!(
            "{} is absent; run `cargo xtask corpus regen {suite}` to record it",
            path.display()
        )
    })?;
    let recorded = parse_baseline(&text, suite)?;

    let mut regressed = Vec::new();
    let mut improved = Vec::new();
    let mut appeared = Vec::new();
    for (case, verdict) in observed {
        match recorded.get(case) {
            Some(expected) if expected.as_str() == verdict.as_str() => {}
            Some(expected) => {
                let line = format!(
                    "  {case}: recorded {expected}, observed {}",
                    verdict.as_str()
                );
                if *verdict == Verdict::Ok {
                    improved.push(line);
                } else {
                    regressed.push(line);
                }
            }
            None => appeared.push(format!("  {case}: {} (not in baseline)", verdict.as_str())),
        }
    }
    let vanished: Vec<String> = recorded
        .keys()
        .filter(|case| !observed.contains_key(*case))
        .map(|case| format!("  {case}: recorded but did not run"))
        .collect();

    if regressed.is_empty() && improved.is_empty() && appeared.is_empty() && vanished.is_empty() {
        eprintln!(
            "corpus: {suite} matches the baseline ({} cases)",
            observed.len()
        );
        return Ok(());
    }

    let mut report = format!("corpus: {suite} diverges from its recorded baseline\n");
    for (label, rows) in [
        ("regressed", &regressed),
        (
            "newly passing (update the baseline and close the register row)",
            &improved,
        ),
        ("not in baseline", &appeared),
        ("missing from this run", &vanished),
    ] {
        if !rows.is_empty() {
            report.push_str(&format!("{label}:\n{}\n", rows.join("\n")));
        }
    }
    report
        .push_str("re-record with `cargo xtask corpus regen <suite>` once the change is intended.");
    Err(report)
}

/// Recorded DREAM verdicts for one suite.
fn parse_baseline(text: &str, suite: &str) -> Result<BTreeMap<String, String>, String> {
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
    Ok(cases
        .iter()
        .filter_map(|(case, verdict)| verdict.as_str().map(|text| (case.clone(), text.to_owned())))
        .collect())
}

fn write_baseline(
    root: &Path,
    suite: &str,
    otp: &BTreeMap<String, Verdict>,
    dream: &BTreeMap<String, Verdict>,
) -> Result<(), String> {
    let matrix = OtpMatrix::load(root)?;
    let corpus_commit = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == "otp")
        .map_or("", |corpus| corpus.commit.as_str());

    let mut body = String::new();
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
         otp_version = \"{}\"\ncorpus_commit = \"{corpus_commit}\"\n\n",
        matrix.erlang
    ));
    body.push_str(&format!("[[suite]]\nname = \"{suite}\"\n\n"));

    body.push_str("[suite.otp]\n");
    for (case, verdict) in otp {
        body.push_str(&format!("{case} = \"{}\"\n", verdict.as_str()));
    }
    body.push_str("\n[suite.dream]\n");
    for (case, verdict) in dream {
        body.push_str(&format!("{case} = \"{}\"\n", verdict.as_str()));
    }

    let divergent: Vec<&String> = dream
        .keys()
        .filter(|case| otp.get(*case) != dream.get(*case))
        .collect();
    if !divergent.is_empty() {
        body.push_str("\n# Classify each of these: ADDRESS / DEFERRED / OUT-OF-DOMAIN.\n");
        for case in &divergent {
            body.push_str(&format!(
                "\n[[suite.divergence]]\ncase = \"{case}\"\notp = \"{}\"\ndream = \"{}\"\n\
                 classification = \"UNCLASSIFIED\"\nnote = \"\"\n",
                otp.get(*case).map_or("absent", |v| v.as_str()),
                dream.get(*case).map_or("absent", |v| v.as_str()),
            ));
        }
    }

    let path = root.join(BASELINE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, body).map_err(|e| format!("writing {}: {e}", path.display()))?;
    eprintln!(
        "corpus: recorded {suite} ({} OTP cases, {} DREAM cases, {} divergent)",
        otp.len(),
        dream.len(),
        divergent.len()
    );
    Ok(())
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

fn dream_binary(root: &Path) -> Result<PathBuf, String> {
    for profile in ["release", "debug"] {
        let candidate = root.join("target").join(profile).join("dreamvm");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("no dreamvm binary under target/{release,debug}; build it first".to_owned())
}

fn locate_suite(corpus: &Path, suite: &str) -> Result<PathBuf, String> {
    for app in ["stdlib", "kernel"] {
        let dir = corpus.join("lib").join(app).join("test");
        if dir.join(format!("{suite}.erl")).is_file() {
            return Ok(dir);
        }
    }
    Err(format!("{suite}.erl is not in the materialized corpus"))
}

/// Copy the suite, its `_data` directory, and its sibling helper modules.
fn copy_suite_inputs(suite_dir: &Path, suite: &str, work: &Path) -> Result<(), String> {
    copy_into(&suite_dir.join(format!("{suite}.erl")), work)?;
    let data = suite_dir.join(format!("{suite}_data"));
    if data.is_dir() {
        copy_tree(&data, &work.join(format!("{suite}_data")))?;
    }
    // Shared helpers (`error_info_lib` and friends) are plain modules beside
    // the suites; a suite that calls one fails with `undef` without it.
    for entry in std::fs::read_dir(suite_dir)
        .map_err(|e| format!("reading {}: {e}", suite_dir.display()))?
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let is_helper = path.extension().is_some_and(|ext| ext == "erl")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.ends_with("_lib"));
        if is_helper {
            copy_into(&path, work)?;
        }
    }
    Ok(())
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
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir, Suite, LogDir]) ->
    code:add_patha(Dir),
    ok = filelib:ensure_dir(filename:join(LogDir, "x")),
    R = ct:run_test([{suite, filename:join(Dir, Suite)},
                     {logdir, LogDir}, {auto_compile, false}]),
    io:format("ct_result|~p~n", [R]),
    halt(0).
"#;
