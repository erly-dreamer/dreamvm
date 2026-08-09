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

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::oracle::workspace_root;
use crate::otp_matrix::OtpMatrix;

/// Where the committed per-case baselines live, one file per suite.
///
/// Per suite rather than one shared file: regenerating a single suite must not
/// be able to drop the others, and a per-suite file makes a re-record show up
/// in review as exactly the suite it touched.
const BASELINE_DIR: &str = "crates/dreamvm-cli/tests/oracles/corpus";

fn baseline_path(root: &Path, suite: &str) -> PathBuf {
    let stem = suite.strip_suffix(".exs").unwrap_or(suite);
    root.join(BASELINE_DIR).join(format!("{stem}.toml"))
}

/// Every suite that has a committed baseline, read from the files themselves.
///
/// `regen-canonical` regenerates whatever is committed rather than a list it
/// carries separately: a hand-maintained roster is a second place to forget a
/// suite, and the failure is silent -- a stale baseline that no bump refreshes.
/// The suite name comes from inside the file because the filename is lossy
/// (`atom_test.toml` is the baseline for `atom_test.exs`).
pub(crate) fn baselined_suites(root: &Path) -> Result<Vec<String>, String> {
    let dir = root.join(BASELINE_DIR);
    let mut suites = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        // No baselines committed yet is not an error; there is nothing to regen.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(suites),
        Err(error) => return Err(format!("reading {}: {error}", dir.display())),
    };
    for entry in entries {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", dir.display()))?
            .path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        let parsed: toml::Value =
            toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
        let names = parsed
            .get("suite")
            .and_then(toml::Value::as_array)
            .ok_or_else(|| format!("{} has no [[suite]] entries", path.display()))?
            .iter()
            .filter_map(|entry| entry.get("name").and_then(toml::Value::as_str));
        suites.extend(names.map(str::to_owned));
    }
    suites.sort();
    Ok(suites)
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

/// Ceiling for a suite with no recorded budget yet.
///
/// Only used while recording. A routine run enforces the budget the baseline
/// carries, which is derived from what the suite actually took.
const UNBUDGETED_CEILING: Duration = Duration::from_secs(45 * 60);

/// Floor for a recorded budget, so a fast suite still tolerates a loaded host.
const MIN_BUDGET: Duration = Duration::from_secs(120);

pub(crate) fn cmd_corpus(action: Option<&str>, suite: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    match action {
        Some("run") => {
            let suite = suite.ok_or("usage: cargo xtask corpus run <suite>")?;
            // A suite that hangs must fail as a suite, not as a hung xtask.
            // `lists_SUITE` once took minutes on DREAM for one BIF at 115x, and
            // `gen_tcp_misc_SUITE` carries a 20-minute timetrap on a single
            // case, so "it is still going" is not a distinguishable state.
            let budget = recorded_budget(&root, suite)?.unwrap_or(UNBUDGETED_CEILING);
            let (observed, _) = dispatch(&root, suite, Engine::Dream, budget)?;
            compare_to_baseline(&root, suite, &observed)
        }
        Some("regen") => {
            let suite = suite.ok_or("usage: cargo xtask corpus regen <suite>")?;
            let (otp, otp_took) = dispatch(&root, suite, Engine::CBeam, UNBUDGETED_CEILING)?;
            let (dream, dream_took) = dispatch(&root, suite, Engine::Dream, UNBUDGETED_CEILING)?;
            // Budget from the slower engine with generous headroom: the point
            // is to catch a hang, not to police a slow host.
            let budget = (otp_took.max(dream_took) * 3).max(MIN_BUDGET);
            write_baseline(&root, suite, &otp, &dream, budget)
        }
        _ => Err("usage: cargo xtask corpus <run|regen> <suite>".to_owned()),
    }
}

/// The wall budget a committed baseline recorded for this suite, if any.
fn recorded_budget(root: &Path, suite: &str) -> Result<Option<Duration>, String> {
    let path = baseline_path(root, suite);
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

/// Which upstream project a suite comes from.
///
/// One decision used twice: it picks the runner, and it picks the corpus
/// commit stamped into the baseline. Deriving those two independently is
/// exactly how every Elixir baseline came to record the *OTP* corpus commit,
/// which would have made an Elixir-corpus bump undetectable from the file it
/// invalidates.
fn corpus_name(suite: &str) -> &'static str {
    if suite.ends_with("_test.exs") || suite.ends_with("_test") {
        "elixir"
    } else {
        "otp"
    }
}

/// Route a suite to the runner its project uses.
///
/// An OTP suite is a Common Test `_SUITE` module; an Elixir suite is an ExUnit
/// `.exs` script. They share the baseline format and the per-case discipline,
/// not the harness.
fn dispatch(
    root: &Path,
    suite: &str,
    engine: Engine,
    budget: Duration,
) -> Result<(BTreeMap<String, Verdict>, Duration), String> {
    let started = Instant::now();
    let verdicts = if corpus_name(suite) == "elixir" {
        run_elixir_suite(root, suite, engine, budget)
    } else {
        run_suite(root, suite, engine, budget)
    }?;
    Ok((verdicts, started.elapsed()))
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
    budget: Duration,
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

    let work = crate::target_dir(root)
        .join("corpus-run")
        .join(format!("{suite}-{}", engine_label(engine)));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("logs"))
        .map_err(|e| format!("creating {}: {e}", work.display()))?;

    // Copy the suite plus its sibling helpers and data directory: OTP suites
    // reference `_data` through `data_dir`, and several call helper modules
    // that live beside them.
    let suite_dir = locate_suite(&corpus, &corpus_entry.paths, suite)?;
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
    // A private epmd on a free port, torn down with the run, for the suites
    // that need one. Sharing the host's epmd would let two corpus runs -- or a
    // corpus run and an unrelated node -- collide on a registered name. The
    // recipe is the one `dream_ct_peer_diff` already proves works.
    let needs_distribution =
        suite_needs_distribution(&read_source(&suite_dir.join(format!("{suite}.erl")))?);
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
            sanitise_node_part(suite),
            engine_label(engine)
        )
    } else {
        // Tells the driver to stay non-distributed.
        "-".to_owned()
    };
    command
        .arg(&work)
        .arg(suite)
        .arg(work.join("logs"))
        .arg(&node_name)
        .arg(CORPUS_COOKIE)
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
        .current_dir(&work);
    let output = crate::run_command_bounded(&mut command, budget)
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

/// Find an Elixir suite anywhere under the materialized corpus.
fn find_suite_file(corpus: &Path, suite: &str) -> Result<PathBuf, String> {
    let wanted = if suite.ends_with(".exs") {
        suite.to_owned()
    } else {
        format!("{suite}.exs")
    };
    let mut found = Vec::new();
    collect_named(corpus, &wanted, &mut found);
    match found.len() {
        0 => Err(format!("{wanted} is not in the materialized Elixir corpus")),
        _ => {
            // Deterministic when a name repeats across apps.
            found.sort();
            Ok(found.remove(0))
        }
    }
}

fn collect_named(dir: &Path, wanted: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() == ".git" {
                continue;
            }
            collect_named(&path, wanted, out);
        } else if entry.file_name() == wanted {
            out.push(path);
        }
    }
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
    let path = baseline_path(root, suite);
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
    budget: Duration,
) -> Result<(), String> {
    let matrix = OtpMatrix::load(root)?;
    // The suite's OWN project, not always OTP: an Elixir baseline stamped with
    // the OTP commit would survive an Elixir-corpus bump unchanged.
    let project = corpus_name(suite);
    let corpus_commit = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == project)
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
         #\n\
         # `budget_secs` is a hang detector derived from what this suite\n\
         # actually took, not a performance assertion. A run that exceeds it\n\
         # fails as a suite rather than hanging the task.\n\n\
         otp_version = \"{}\"\ncorpus_commit = \"{corpus_commit}\"\n\
         budget_secs = {}\n\n",
        matrix.erlang,
        budget.as_secs()
    ));
    body.push_str(&format!("[[suite]]\nname = \"{suite}\"\n\n"));

    body.push_str("[suite.otp]\n");
    for (case, verdict) in otp {
        // ExUnit case names carry spaces, slashes and parens
        // ("doctest Atom.to_string/1 (1)"), none of which are valid bare TOML
        // keys, so every key is quoted regardless of project.
        body.push_str(&format!("{} = \"{}\"\n", toml_key(case), verdict.as_str()));
    }
    body.push_str("\n[suite.dream]\n");
    for (case, verdict) in dream {
        body.push_str(&format!("{} = \"{}\"\n", toml_key(case), verdict.as_str()));
    }

    // The UNION of both engines' case names, not just DREAM's. A case OTP runs
    // and DREAM never starts is a divergence -- arguably the most serious kind,
    // because nothing failed and so nothing drew attention. Iterating DREAM's
    // keys alone made those invisible: `base_test.exs` recorded 291 OTP cases
    // against 182 DREAM cases and still reported "0 divergent". The rendering
    // below already had an `absent` arm for exactly this, which never fired.
    let divergent: Vec<&String> = otp
        .keys()
        .chain(dream.keys())
        .collect::<BTreeSet<&String>>()
        .into_iter()
        .filter(|case| otp.get(*case) != dream.get(*case))
        .collect();
    let path = baseline_path(root, suite);
    // Carry forward the classification and note for any case that is still
    // divergent. Verdicts are regenerated from the engines, but the taxonomy
    // and the reasoning are the human contribution to this file -- discarding
    // them on every re-record would make the classification discipline
    // unenforceable in practice.
    let retained = std::fs::read_to_string(&path)
        .ok()
        .map(|text| retained_classifications(&text))
        .unwrap_or_default();

    if !divergent.is_empty() {
        body.push_str(
            "\n# Classify each of these: ADDRESS / DEFERRED / OUT-OF-DOMAIN.\n\
             # `absent` means that engine never ran the case at all.\n",
        );
        for case in &divergent {
            let (classification, note) = retained
                .get(*case)
                .cloned()
                .unwrap_or_else(|| ("UNCLASSIFIED".to_owned(), String::new()));
            body.push_str(&format!(
                "\n[[suite.divergence]]\ncase = {}\notp = \"{}\"\ndream = \"{}\"\n\
                 classification = \"{classification}\"\nnote = \"\"\"\n{note}\n\"\"\"\n",
                toml_key(case),
                otp.get(*case).map_or("absent", |v| v.as_str()),
                dream.get(*case).map_or("absent", |v| v.as_str()),
            ));
        }
    }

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

/// Find the directory holding a suite, searching the manifest's own paths.
///
/// The search roots come from `[canonical.corpus.otp].paths` rather than a
/// hardcoded list, so widening the sparse checkout is a manifest edit. A
/// hardcoded `lib/{stdlib,kernel}/test` is what made `erts/emulator/test`
/// unreachable no matter what the manifest said.
fn locate_suite(corpus: &Path, paths: &[String], suite: &str) -> Result<PathBuf, String> {
    for root in paths {
        let dir = corpus.join(root);
        if dir.join(format!("{suite}.erl")).is_file() {
            return Ok(dir);
        }
    }
    Err(format!(
        "{suite}.erl is not under any corpus path ({})",
        paths.join(", ")
    ))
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
fn copy_suite_inputs(suite_dir: &Path, suite: &str, work: &Path) -> Result<(), String> {
    let suite_source = suite_dir.join(format!("{suite}.erl"));
    copy_into(&suite_source, work)?;
    let data = suite_dir.join(format!("{suite}_data"));
    if data.is_dir() {
        copy_tree(&data, &work.join(format!("{suite}_data")))?;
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
    }
    Ok(())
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
/// Distribution failing is NOT fatal: a suite that never starts a peer still
/// runs, and reporting the whole suite as an error would lose that coverage.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir, Suite, LogDir, NodeName, Cookie]) ->
    code:add_patha(Dir),
    ok = filelib:ensure_dir(filename:join(LogDir, "x")),
    start_distribution(NodeName, Cookie),
    R = ct:run_test([{suite, filename:join(Dir, Suite)},
                     {logdir, LogDir}, {auto_compile, false}]),
    io:format("ct_result|~p~n", [R]),
    halt(0).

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
    suite: &str,
    engine: Engine,
    budget: Duration,
) -> Result<BTreeMap<String, Verdict>, String> {
    let matrix = OtpMatrix::load(root)?;
    let corpus_entry = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == "elixir")
        .ok_or("otp-matrix.toml has no [canonical.corpus.elixir]")?;
    let corpus = crate::upstream_corpus::materialize(root, corpus_entry)?;

    // Locate the file rather than assuming a directory.
    //
    // `test/elixir/<name>` is only ONE of the roots: Elixir's tests are spread
    // across ten of them -- `lib/elixir/test/elixir/kernel`,
    // `lib/mix/test/mix/tasks`, `lib/ex_unit/test/ex_unit`,
    // `lib/elixir/test/elixir/calendar` and more. Hardcoding the first made 51
    // of 182 suites unrecordable with "not in the materialized Elixir corpus"
    // while the file sat two directories away. Same defect as `locate_suite`'s
    // hardcoded `lib/{stdlib,kernel}/test`, in the sibling runner.
    let absolute = find_suite_file(&corpus, suite)?;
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
        .current_dir(&cwd);
    let output = crate::run_command_bounded(&mut command, budget)
        .map_err(|e| format!("running {suite} under {}: {e}", engine_label(engine)))?;

    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let verdicts = parse_exunit_trace(&text);
    if verdicts.is_empty() {
        return Err(format!(
            "{suite} under {} produced no per-test lines:\n{text}",
            engine_label(engine)
        ));
    }
    Ok(verdicts)
}

/// Extract per-test verdicts from ExUnit's trace output.
///
/// A completed test prints `* <name> (<time>ms)`; a failure is additionally
/// listed as `N) <name> (<Module>)` in the failure section. Recording the
/// failure section last lets it overwrite the completion line, so a test that
/// ran and then failed is `failed` rather than `ok`.
fn parse_exunit_trace(text: &str) -> BTreeMap<String, Verdict> {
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

/// Where the generated per-language status pages live.
const STATUS_DIR: &str = "docs/reference";

/// One suite's contribution to a status page.
struct SuiteStatus {
    name: String,
    cases: usize,
    agreeing: usize,
    divergences: Vec<(String, String, String)>,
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
pub(crate) fn cmd_corpus_status(check: bool) -> Result<(), String> {
    let root = workspace_root()?;
    // Coverage belongs on the page, not only behind a command. The count of
    // suites WITHOUT a baseline is the number most easily lost track of, and a
    // page that reports only what has been run overstates what is known.
    let candidates = candidate_suites(&root).unwrap_or_default();
    let mut by_project: BTreeMap<&'static str, Vec<SuiteStatus>> = BTreeMap::new();
    for suite in baselined_suites(&root)? {
        let status = read_suite_status(&root, &suite)?;
        by_project
            .entry(corpus_name(&suite))
            .or_default()
            .push(status);
    }

    let mut stale = Vec::new();
    for (project, mut suites) in by_project {
        suites.sort_by(|a, b| a.name.cmp(&b.name));
        let available = candidates.get(project).map_or(0, Vec::len);
        let rendered = render_status(project, &suites, available);
        let path = root
            .join(STATUS_DIR)
            .join(format!("corpus-status-{project}.md"));
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current == rendered {
            continue;
        }
        if check {
            stale.push(path.display().to_string());
        } else {
            std::fs::write(&path, &rendered)
                .map_err(|e| format!("writing {}: {e}", path.display()))?;
            eprintln!("corpus status: wrote {}", path.display());
        }
    }

    if stale.is_empty() {
        if check {
            eprintln!("corpus status: generated pages are current -- ok");
        }
        return Ok(());
    }
    Err(format!(
        "generated corpus status pages are stale:\n  {}\nRun `cargo xtask corpus status`.",
        stale.join("\n  ")
    ))
}

fn read_suite_status(root: &Path, suite: &str) -> Result<SuiteStatus, String> {
    let path = baseline_path(root, suite);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let parsed: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    let entry = parsed
        .get("suite")
        .and_then(toml::Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(suite))
        })
        .ok_or_else(|| format!("{} has no entry for {suite}", path.display()))?;
    let cases = entry
        .get("dream")
        .and_then(toml::Value::as_table)
        .map_or(0, toml::map::Map::len);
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
    Ok(SuiteStatus {
        name: suite.to_owned(),
        cases,
        agreeing: cases.saturating_sub(divergences.len()),
        divergences,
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
    let clean = suites.iter().filter(|s| s.divergences.is_empty()).count();

    let mut out = String::new();
    out.push_str(&format!("# {label} conformance status\n\n"));
    out.push_str(
        "**Generated by `cargo xtask corpus status` — do not edit.** The source of truth is the\n\
         per-case baselines under `crates/dreamvm-cli/tests/oracles/corpus/`, and the integrity\n\
         tier fails when this page drifts from them.\n\n",
    );
    out.push_str(&format!(
        "Each suite below is {label}'s **own** test suite, run unmodified on both C BEAM and\n\
         DREAM. A case only appears as a divergence when the two engines *disagree*: anything\n\
         that fails identically on both — a missing host capability, an absent C artifact — is\n\
         not DREAM's and is not listed.\n\n"
    ));
    out.push_str(&format!(
        "{} suites, {total_cases} cases, {total_agree} agreeing with C BEAM. \
         {clean} suites match completely.\n\n",
        suites.len()
    ));
    if available > suites.len() {
        out.push_str(&format!(
            "**Coverage: {} of {available} suites in the fetched corpus have a baseline; \
             {} do not.** A suite without one has not been run against DREAM at all, so \
             nothing above speaks for it either way.\n\n",
            suites.len(),
            available - suites.len()
        ));
    }

    out.push_str("| Suite | Cases | Agreeing | Divergent |\n|---|---:|---:|---:|\n");
    for suite in suites {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            suite.name,
            suite.cases,
            suite.agreeing,
            suite.divergences.len()
        ));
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
        out.push_str(&format!("### `{}`\n\n", suite.name));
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

/// Every suite the fetched corpus offers, by project.
///
/// The candidate set is discovered from the corpus rather than listed: the
/// manifest's `paths` are sparse-checkout roots, so a file upstream adds to an
/// existing directory arrives with no edit here. What has to be checked is that
/// each one is accounted for.
fn candidate_suites(root: &Path) -> Result<BTreeMap<&'static str, Vec<String>>, String> {
    let matrix = OtpMatrix::load(root)?;
    let mut found: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for corpus in &matrix.corpora {
        let Ok(checkout) = crate::upstream_corpus::materialize(root, corpus) else {
            continue;
        };
        let project: &'static str = if corpus.name == "elixir" {
            "elixir"
        } else {
            "otp"
        };
        let (suffix, strip): (&str, &str) = match project {
            "elixir" => ("_test.exs", ""),
            _ => ("_SUITE.erl", ".erl"),
        };
        let mut names = Vec::new();
        collect_matching(&checkout, suffix, strip, &mut names)?;
        names.sort();
        names.dedup();
        found.entry(project).or_default().extend(names);
    }
    for names in found.values_mut() {
        names.sort();
        names.dedup();
    }
    Ok(found)
}

fn collect_matching(
    dir: &Path,
    suffix: &str,
    strip: &str,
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
            collect_matching(&path, suffix, strip, out)?;
            continue;
        }
        let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
            continue;
        };
        if file.ends_with(suffix) {
            out.push(file.strip_suffix(strip).unwrap_or(file).to_owned());
        }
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
    let baselined: BTreeSet<String> = baselined_suites(&root)?.into_iter().collect();
    let candidates = candidate_suites(&root)?;

    let mut missing_total = 0usize;
    let mut report = String::new();
    for (project, names) in &candidates {
        let missing: Vec<&String> = names.iter().filter(|n| !baselined.contains(*n)).collect();
        missing_total += missing.len();
        report.push_str(&format!(
            "  {project}: {} of {} suites baselined, {} without one\n",
            names.len() - missing.len(),
            names.len(),
            missing.len()
        ));
    }
    // A baseline whose suite is no longer in the corpus is the other direction:
    // the version moved under us.
    let all_candidates: BTreeSet<&String> = candidates.values().flatten().collect();
    let orphaned: Vec<&String> = baselined
        .iter()
        .filter(|name| !all_candidates.contains(name))
        .collect();

    eprint!("corpus coverage:\n{report}");
    if !orphaned.is_empty() {
        eprintln!(
            "  orphaned baselines (suite gone from the corpus): {}",
            orphaned
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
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
    Ok(())
}

/// `cargo xtask corpus-regen-all [--jobs N] [--only PATTERN]` -- record a
/// baseline for every corpus suite that has none, several at a time.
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
pub(crate) fn cmd_corpus_regen_all(jobs: Option<usize>, only: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    let baselined: BTreeSet<String> = baselined_suites(&root)?.into_iter().collect();
    let candidates = candidate_suites(&root)?;

    let mut queue: Vec<String> = candidates
        .values()
        .flatten()
        .filter(|name| !baselined.contains(*name))
        .filter(|name| only.is_none_or(|pattern| name.contains(pattern)))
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
    let mut queue: Vec<String> = baselined_suites(&root)?
        .into_iter()
        .filter(|name| only.is_none_or(|pattern| name.contains(pattern)))
        .collect();
    queue.sort();
    if queue.is_empty() {
        eprintln!("corpus run-all: no committed baselines to verify");
        return Ok(());
    }
    drive_parallel(&root, "run", queue, jobs)
}

/// Drive `cargo xtask corpus <action> <suite>` across a queue, N at a time.
fn drive_parallel(
    root: &Path,
    action: &str,
    queue: Vec<String>,
    jobs: Option<usize>,
) -> Result<(), String> {
    // Materialise every corpus once, before any thread starts.
    let matrix = OtpMatrix::load(root)?;
    for corpus in &matrix.corpora {
        let _ = crate::upstream_corpus::materialize(root, corpus)?;
    }

    let jobs = jobs.unwrap_or_else(default_jobs).max(1);
    eprintln!(
        "corpus {action}-all: {} suite(s), {jobs} at a time",
        queue.len()
    );

    let total = queue.len();
    let pending = std::sync::Mutex::new(queue);
    let failures = std::sync::Mutex::new(Vec::<String>::new());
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
                    let outcome = Command::new("cargo")
                        .args(["xtask", "corpus", action, &suite])
                        .current_dir(root)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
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
            let retried = Command::new("cargo")
                .args(["xtask", "corpus", action, &suite])
                .current_dir(root)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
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
    let listed = failures.join("\n  ");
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
    use super::corpus_name;

    #[test]
    fn a_suite_is_attributed_to_its_own_upstream_project() {
        // The routing decision and the baseline's corpus stamp must agree,
        // because they are the same question asked twice.
        assert_eq!(corpus_name("lists_SUITE"), "otp");
        assert_eq!(corpus_name("gen_tcp_misc_SUITE"), "otp");
        assert_eq!(corpus_name("atom_test.exs"), "elixir");
        assert_eq!(corpus_name("atom_test"), "elixir");
    }
}
