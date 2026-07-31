//! fprof fixtures + oracle + project-probe oracle (erly-fprof,
//! erly-project-probe differential oracles)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_command, write_oracle_file, xtask_dir,
};

// ===========================================================================
// fprof fixtures + oracle (erly-fprof differential oracle)
// ===========================================================================

const FPROF_FIXTURE_DIR_REL: &str = "crates/erly-fprof/tests/fixtures";
const FPROF_PROBE_REL: &str = "oracles/fprof/probe.erl";
const FPROF_ORACLE_REL: &str = "../erly-fprof/tests/fixtures/fprof_oracle.toml";

const FPROF_FIXTURE_NAMES: &[&str] = &[
    "prime-fold-typical",
    "exception-throw",
    "gc-major-collection",
    "spawn-events",
];

/// Erlang escript that drives fprof to produce a trace file at
/// the given destination path.
const FPROF_GEN_ERL: &str = include_str!("../../oracles/fprof/gen.erl");

pub fn gen_fprof_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(FPROF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_fprof_fixtures.erl");
    fs::write(&script_path, FPROF_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("prime_fold_typical", "prime-fold-typical"),
        ("exception_throw", "exception-throw"),
        ("gc_major_collection", "gc-major-collection"),
        ("spawn_events", "spawn-events"),
    ];

    for (scenario, dirname) in scenarios {
        let dest_dir = fixtures_dest.join(dirname);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_file = dest_dir.join("fprof.trace");
        let dest_str = dest_file
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_file:?}"))?
            .to_string();
        eprintln!("gen-fprof-fixtures: generating {scenario} -> {dirname} ...");
        let status = mise_exec_for_canonical("escript")?
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }
    }

    eprintln!(
        "gen-fprof-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum FprofOracleEntry {
    /// Decode-layer oracle: per-tag event counts and per-MFA call counts.
    /// One entry per fixture. Asserted by `oracle_matches_every_fixture`.
    #[serde(rename = "profile")]
    Profile {
        fixture: String,
        /// Total OTP dbg:trace_client record count (includes records our
        /// parser rejects as structural errors).
        event_count: u32,
        /// Number of records our streaming parser rejects as structural errors
        /// (e.g. plain call records without {cp,_}).  Zero for clean fixtures.
        /// Omitted from TOML when zero via serde's skip_serializing_if.
        #[serde(skip_serializing_if = "is_zero")]
        parse_errors: u32,
        /// Per-tag event counts for decoded events only (not errors).
        tag_counts: Vec<(String, u32)>,
        top_mfa_calls: Vec<(String, u32)>,
        /// Per-event sequence oracle: first N events (up to 50) as
        /// symbolized entries.  Each string has the form
        /// `"tag,PSYM[,key=val...]"` where PSYM is a deterministic
        /// pid symbol ("P1", "P2", ...) assigned in first-seen order.
        /// Real pid values and timestamps are not included (non-deterministic).
        event_sequence: Vec<String>,
    },
    /// Analysis-layer oracle: per-MFA CNT/ACC/OWN from `fprof:analyse/1`.
    /// One entry per fixture. Asserted by `analysis_oracle_matches_every_fixture`.
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        /// Per-MFA timings in lexical MFA order.
        /// Each entry: (mfa_string, cnt, acc_us, own_us).
        mfa_timings: Vec<(String, u64, i64, i64)>,
    },
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

pub fn gen_fprof_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(FPROF_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(FPROF_PROBE_REL);
    let output = xtask_dir.join(FPROF_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;
    let fixture_paths: Vec<PathBuf> = FPROF_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("fprof.trace"))
        .collect();
    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "fprof fixture {} missing; run `cargo xtask gen-fprof-fixtures` first",
                path.display()
            ));
        }
    }
    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    // Run the probe; it emits lines of the form:
    //   <basename>\tprofile\t...
    //   <basename>\tanalysis\t...
    // The analysis line may be absent for a fixture whose fprof:profile/1 or
    // fprof:analyse/1 call fails (e.g. exception-throw has plain call records
    // that fprof.erl:2345-2350 rejects with {incorrect_trace_data}).  We match
    // by fixture basename so that a missing analysis line for fixture N does not
    // cause the analysis from fixture N+1 to be attributed to fixture N (the
    // positional-index bug that caused spawn-events analysis to appear under the
    // gc-major-collection label when exception-throw's analysis was absent).
    let all_lines = run_fprof_probe(&probe, &stdin_lines)?;

    // Separate lines by kind.  The probe emits the fixture directory name
    // (e.g. "gc-major-collection") as the first column of every line, so
    // analysis lines are keyed by that name for reliable per-fixture lookup.
    // An analysis line may be absent for a fixture whose fprof:profile/1 or
    // fprof:analyse/1 call fails -- name-based matching prevents the
    // positional-index bug where a missing analysis line shifts all subsequent
    // entries onto the wrong fixture.
    let mut profile_lines: Vec<&str> = Vec::new();
    let mut analysis_by_name: std::collections::HashMap<&str, &str> =
        std::collections::HashMap::new();
    for line in &all_lines {
        let tab1 = line.find('\t').unwrap_or(line.len());
        let fixture_name = &line[..tab1];
        let rest = if tab1 < line.len() {
            &line[tab1 + 1..]
        } else {
            ""
        };
        let tab2 = rest.find('\t').unwrap_or(rest.len());
        let kind = &rest[..tab2];
        match kind {
            "profile" => profile_lines.push(line),
            "analysis" => {
                analysis_by_name.insert(fixture_name, line);
            }
            _ => {}
        }
    }

    if profile_lines.len() != fixture_paths.len() {
        return Err(format!(
            "expected {} profile lines from probe, got {}",
            fixture_paths.len(),
            profile_lines.len()
        ));
    }

    let mut entries: Vec<FprofOracleEntry> = Vec::new();
    for (i, fixture_path) in fixture_paths.iter().enumerate() {
        let fixture = fixture_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        entries.push(parse_fprof_profile_line(fixture_path, profile_lines[i])?);

        // Look up the analysis line by fixture directory name rather than by
        // position so that a missing analysis entry for one fixture does not
        // shift all subsequent entries.  The probe now emits the fixture
        // directory name (e.g. "gc-major-collection") as the first column.
        if let Some(&al) = analysis_by_name.get(fixture.as_str()) {
            entries.push(parse_fprof_analysis_line(&fixture, al)?);
        } else {
            eprintln!("gen-fprof-oracle: no analysis line for {fixture}, skipping");
        }
    }

    let header = format!(
        "# fprof_oracle.toml -- committed differential oracle for erly-fprof\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-fprof-fixtures\n\
         #   cargo xtask gen-fprof-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/fprof/probe.erl\n\
         # Fixtures:    crates/erly-fprof/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"profile\" -- one per fixture; decode-layer oracle.\n\
         #     fixture, event_count,\n\
         #     tag_counts: list of (tag-name, count) sorted by tag,\n\
         #     top_mfa_calls: top 20 MFAs by call count, sorted lex,\n\
         #     event_sequence: first N (<=50) events as symbolized strings\n\
         #       \"tag,PSYM[,key=val...]\" -- pid identity preserved as P1/P2/...\n\
         #       in first-seen order; timestamps excluded (non-deterministic).\n\
         #   kind = \"analysis\" -- one per fixture; analysis-layer oracle.\n\
         #     fixture, mfa_timings: (mfa, cnt, acc_us, own_us) sorted lex.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-fprof-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Run the fprof probe and collect all output lines (2 per fixture).
/// Unlike `run_probe`, does not enforce a 1:1 line count.
fn run_fprof_probe(probe: &std::path::Path, stdin_lines: &[String]) -> Result<Vec<String>, String> {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = mise_exec_for_canonical("escript")?
        .arg(probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning fprof probe: {e}"))?;

    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| "probe stdin not piped".to_string())?;
        for line in stdin_lines {
            writeln!(stdin, "{line}").map_err(|e| format!("writing to probe stdin: {e}"))?;
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for fprof probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("fprof probe exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    let lines: Vec<String> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    Ok(lines)
}

fn parse_fprof_profile_line(fixture_path: &Path, line: &str) -> Result<FprofOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            fixture_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!(
            "probe error for {}: {rest}",
            fixture_path.display()
        ));
    }
    // Fixture name is the parent directory's basename, since each
    // fixture lives at <fixture-name>/fprof.trace.
    let fixture = fixture_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    if parts[1] != "profile" || parts.len() < 6 {
        return Err(format!(
            "unrecognised fprof probe line for {}: {line:?}",
            fixture_path.display()
        ));
    }
    let event_count: u32 = parts[2]
        .parse()
        .map_err(|e| format!("event_count for {fixture}: {e}"))?;
    let tag_counts =
        parse_kv_list(parts[3]).map_err(|e| format!("tag_counts for {fixture}: {e}"))?;
    let top_mfa_calls =
        parse_kv_list(parts[4]).map_err(|e| format!("top_mfa_calls for {fixture}: {e}"))?;
    let event_sequence =
        parse_event_sequence(parts[5]).map_err(|e| format!("event_sequence for {fixture}: {e}"))?;
    Ok(FprofOracleEntry::Profile {
        fixture,
        event_count,
        // parse_errors is set to 0 in generated output.  For fixtures that
        // contain structural-error records (e.g. exception-throw, which has
        // plain call records from erlang:trace_pattern), update the TOML
        // manually after generation and add the parse_errors field.
        parse_errors: 0,
        tag_counts,
        top_mfa_calls,
        event_sequence,
    })
}

fn parse_fprof_analysis_line(fixture: &str, line: &str) -> Result<FprofOracleEntry, String> {
    // Format: <basename>\tanalysis\t<mfa_timings>
    // mfa_timings = "Mod:Fun/A:cnt=C,acc=A,own=O|..."
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 3 {
        return Err(format!("analysis line too short for {fixture}: {line:?}"));
    }
    if parts[1] != "analysis" {
        return Err(format!(
            "expected 'analysis' kind for {fixture}, got {:?}: {line:?}",
            parts[1]
        ));
    }
    let mfa_timings =
        parse_mfa_timings(parts[2]).map_err(|e| format!("mfa_timings for {fixture}: {e}"))?;
    Ok(FprofOracleEntry::Analysis {
        fixture: fixture.to_string(),
        mfa_timings,
    })
}

/// Parse "|"-separated MFA timing entries.
/// Each entry: "Mod:Fun/A:cnt=C,acc=A,own=O"
fn parse_mfa_timings(s: &str) -> Result<Vec<(String, u64, i64, i64)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in s.split('|') {
        // entry = "Mod:Fun/A:cnt=C,acc=A,own=O"
        // Find the last ':' that separates the MFA from the timing fields.
        // MFA itself can contain ':' (e.g. "erlang:demonitor/1").
        // The timing part is "cnt=C,acc=A,own=O".
        // Strategy: split on '|' gives entries; for each entry find
        // ":cnt=" as the separator between MFA and timings.
        let sep = ":cnt=";
        let pos = entry
            .find(sep)
            .ok_or_else(|| format!("missing ':cnt=' separator in {entry:?}"))?;
        let mfa_str = entry[..pos].to_string();
        let timing_str = &entry[pos + 1..]; // "cnt=C,acc=A,own=O"
        let kvs = parse_timing_kvs(timing_str)?;
        let cnt = kvs
            .get("cnt")
            .copied()
            .ok_or_else(|| format!("missing cnt in {entry:?}"))? as u64;
        let acc = kvs
            .get("acc")
            .copied()
            .ok_or_else(|| format!("missing acc in {entry:?}"))? as i64;
        let own = kvs
            .get("own")
            .copied()
            .ok_or_else(|| format!("missing own in {entry:?}"))? as i64;
        out.push((mfa_str, cnt, acc, own));
    }
    Ok(out)
}

fn parse_timing_kvs(s: &str) -> Result<std::collections::HashMap<&str, i64>, String> {
    let mut map = std::collections::HashMap::new();
    for kv in s.split(',') {
        let (k, v) = kv
            .split_once('=')
            .ok_or_else(|| format!("missing '=' in {kv:?}"))?;
        let n: i64 = v
            .parse()
            .map_err(|e| format!("non-integer value for {k}: {e}"))?;
        map.insert(k, n);
    }
    Ok(map)
}

/// Parse the event-sequence field produced by `render_event_sequence` in the
/// probe.  The field is `"|"`-separated; each entry is a raw string of the
/// form `"tag,PSYM[,key=val...]"`.  We return the entries verbatim -- the
/// oracle TOML stores them as an array of strings and the test compares
/// them against our own symbolized output.
fn parse_event_sequence(s: &str) -> Result<Vec<String>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    Ok(s.split('|').map(|e| e.to_string()).collect())
}

/// Parse "key1=N1,key2=N2,..." into a Vec<(String, u32)> in
/// the order the probe emitted them (which is already sorted).
fn parse_kv_list(s: &str) -> Result<Vec<(String, u32)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in s.split(',') {
        let (k, v) = entry
            .split_once('=')
            .ok_or_else(|| format!("entry missing `=`: {entry:?}"))?;
        let n: u32 = v
            .parse()
            .map_err(|e| format!("non-integer count for {k:?}: {e}"))?;
        out.push((k.to_string(), n));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// gen-project-probe-oracle
// ---------------------------------------------------------------------------

/// Regenerate the erly-project-probe differential oracle.
///
/// Runs `mix deps.tree --format=plain`, `rebar3 tree`, `gleam deps tree`, and
/// `gleam deps list` against the fixture projects in
/// `crates/erly-project-probe/tests/fixtures/projects/` and writes verbatim
/// stdout to the corresponding oracle files under
/// `crates/erly-project-probe/tests/fixtures/oracle/`.
///
/// Requires mix, rebar3, and gleam on PATH (pinned via `mise.toml`).
pub fn gen_project_probe_oracle() -> Result<(), String> {
    let xtask = xtask_dir();
    let workspace_root = xtask
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let probe_dir = workspace_root.join("crates").join("erly-project-probe");
    let fixtures_dir = probe_dir.join("tests").join("fixtures");
    let projects_dir = fixtures_dir.join("projects");
    let oracle_dir = fixtures_dir.join("oracle");

    std::fs::create_dir_all(&oracle_dir)
        .map_err(|e| format!("could not create oracle dir: {e}"))?;

    // Capture tool versions for provenance. Each tool prints version on its
    // first line; we trim and embed it so a reviewer reading an oracle file
    // can see exactly which tool produced the body.
    let mix_version = run_command(Command::new("mix").arg("--version"), "mix")
        .map(|s| s.lines().last().unwrap_or("unknown").trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let rebar3_version = run_command(Command::new("rebar3").arg("--version"), "rebar3")
        .map(|s| s.lines().next().unwrap_or("unknown").trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let gleam_version = run_command(Command::new("gleam").arg("--version"), "gleam")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());

    // --- mix deps.tree ---
    {
        let mix_root = projects_dir.join("mix_demo");
        eprintln!(
            "gen-project-probe-oracle: running mix deps.tree in {}",
            mix_root.display()
        );
        let out = std::process::Command::new("mix")
            .args(["deps.tree", "--format=plain"])
            .current_dir(&mix_root)
            .output()
            .map_err(|e| format!("failed to spawn mix: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("mix deps.tree failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# erly-project-probe oracle: mix::deps.tree\n\
# Tool: {mix_version}\n\
# Captured against fixtures/projects/mix_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout (--format=plain).\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("mix_demo.deps_tree.txt"), contents)
            .map_err(|e| format!("could not write mix oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote mix_demo.deps_tree.txt");
    }

    // --- rebar3 tree ---
    {
        let rebar3_root = projects_dir.join("rebar3_demo");
        eprintln!(
            "gen-project-probe-oracle: running rebar3 tree in {}",
            rebar3_root.display()
        );
        let out = std::process::Command::new("rebar3")
            .arg("tree")
            .current_dir(&rebar3_root)
            .output()
            .map_err(|e| format!("failed to spawn rebar3: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("rebar3 tree failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# erly-project-probe oracle: rebar3::tree\n\
# Tool: {rebar3_version}\n\
# Captured against fixtures/projects/rebar3_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout (ANSI codes and \\x{{NNNN}} Latin-1\n\
# escapes preserved; the parser handles both).\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("rebar3_demo.tree.txt"), contents)
            .map_err(|e| format!("could not write rebar3 oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote rebar3_demo.tree.txt");
    }

    // --- gleam deps tree ---
    {
        let gleam_root = projects_dir.join("gleam_demo");
        eprintln!(
            "gen-project-probe-oracle: running gleam deps tree in {}",
            gleam_root.display()
        );
        let out = std::process::Command::new("gleam")
            .args(["deps", "tree"])
            .current_dir(&gleam_root)
            .output()
            .map_err(|e| format!("failed to spawn gleam (deps tree): {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("gleam deps tree failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# erly-project-probe oracle: gleam::deps tree\n\
# Tool: {gleam_version}\n\
# Captured against fixtures/projects/gleam_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout (real UTF-8 box-drawing characters).\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("gleam_demo.deps_tree.txt"), contents)
            .map_err(|e| format!("could not write gleam tree oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote gleam_demo.deps_tree.txt");
    }

    // --- gleam deps list ---
    {
        let gleam_root = projects_dir.join("gleam_demo");
        eprintln!(
            "gen-project-probe-oracle: running gleam deps list in {}",
            gleam_root.display()
        );
        let out = std::process::Command::new("gleam")
            .args(["deps", "list"])
            .current_dir(&gleam_root)
            .output()
            .map_err(|e| format!("failed to spawn gleam (deps list): {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("gleam deps list failed: {stderr}"));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        let header = format!(
            "# erly-project-probe oracle: gleam::deps list\n\
# Tool: {gleam_version}\n\
# Captured against fixtures/projects/gleam_demo/\n\
# Regenerate via: cargo xtask gen-project-probe-oracle\n\
#\n\
# Body below is verbatim stdout.\n"
        );
        let contents = format!("{header}{body}");
        std::fs::write(oracle_dir.join("gleam_demo.deps_list.txt"), contents)
            .map_err(|e| format!("could not write gleam list oracle: {e}"))?;
        eprintln!("gen-project-probe-oracle: wrote gleam_demo.deps_list.txt");
    }

    eprintln!("gen-project-probe-oracle: done");
    Ok(())
}
