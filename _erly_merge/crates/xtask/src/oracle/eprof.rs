//! eprof fixtures + oracle (erly-eprof differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// gen-eprof-fixtures / gen-eprof-oracle
// ===========================================================================

const EPROF_FIXTURE_DIR_REL: &str = "crates/erly-eprof/tests/fixtures";
const EPROF_PROBE_REL: &str = "oracles/eprof/probe.erl";
const EPROF_ORACLE_REL: &str = "../erly-eprof/tests/fixtures/eprof_oracle.toml";

const EPROF_FIXTURE_NAMES: &[&str] = &[
    "procs-typical",
    "total-typical",
    "multi-process",
    "empty",
    "filtered-empty",
    "unicode-module",
];

/// Erlang escript that drives eprof to produce a log file and a
/// companion `.oracle.term` file at the given destination directory.
///
/// Invoked as: `escript <script> <scenario> <dest_dir>`
///
/// For each scenario the escript:
///   1. Runs the workload under eprof, writes `<dest_dir>/eprof.log`.
///   2. Extracts the underlying bpd integer state before formatting.
///   3. Writes `<dest_dir>/oracle.term` -- a structured Erlang term
///      holding the data the Rust oracle test will compare against.
///
/// oracle.term shape:
///   {Mode, [{PidString, TotalCalls, TotalUs, TopMfas}]}
///   Mode = procs | total
///   TopMfas = [{MfaString, Calls, Us}]  -- top 20, lex-sorted
const EPROF_GEN_ERL: &str = include_str!("../../oracles/eprof/gen.erl");

pub fn gen_eprof_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(EPROF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_eprof_fixtures.erl");
    fs::write(&script_path, EPROF_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    // (scenario atom name, directory name)
    let scenarios: &[(&str, &str)] = &[
        ("procs_typical", "procs-typical"),
        ("total_typical", "total-typical"),
        ("multi_process", "multi-process"),
        ("empty", "empty"),
        ("filtered_empty", "filtered-empty"),
        ("unicode_module", "unicode-module"),
    ];

    for (scenario, dirname) in scenarios {
        let dest_dir = fixtures_dest.join(dirname);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("removing prior {}: {e}", dest_dir.display()))?;
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
        let dest_str = dest_dir
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest_dir:?}"))?
            .to_string();
        eprintln!("gen-eprof-fixtures: generating {scenario} -> {dirname} ...");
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
        "gen-eprof-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum EprofOracleEntry {
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        mode: String,
        processes: Vec<EprofOracleProcess>,
    },
}

#[derive(Serialize)]
struct EprofOracleProcess {
    pid: String,
    total_calls: u64,
    total_us: u64,
    top_mfa_calls: Vec<(String, u64, u64)>,
}

pub fn gen_eprof_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(EPROF_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(EPROF_PROBE_REL);
    let output = xtask_dir.join(EPROF_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    // The probe reads oracle.term paths (one per fixture directory).
    let oracle_paths: Vec<PathBuf> = EPROF_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("oracle.term"))
        .collect();

    for path in &oracle_paths {
        if !path.exists() {
            return Err(format!(
                "eprof oracle.term {} missing; run `cargo xtask gen-eprof-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = oracle_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {p:?}"))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EprofOracleEntry> = oracle_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_eprof_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# eprof_oracle.toml -- committed differential oracle for erly-eprof\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-eprof-fixtures\n\
         #   cargo xtask gen-eprof-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/eprof/probe.erl\n\
         # Fixtures:    crates/erly-eprof/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"analysis\" -- one per fixture; fields:\n\
         #     fixture, mode (procs|total),\n\
         #     processes: list of {{pid, total_calls, total_us, top_mfa_calls}}\n\
         #       top_mfa_calls: top 20 MFAs by call count, lex-sorted,\n\
         #                      each entry is [mfa_string, calls, time_us]\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-eprof-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_eprof_oracle_line(oracle_path: &Path, line: &str) -> Result<EprofOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            oracle_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", oracle_path.display()));
    }
    // Fixture name is the parent directory's basename.
    let fixture = oracle_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "analysis" || parts.len() < 4 {
        return Err(format!(
            "unrecognised eprof probe line for {}: {line:?}",
            oracle_path.display()
        ));
    }

    let mode = parts[2].to_string();
    let proc_block = parts[3];

    let processes = parse_eprof_processes(proc_block, &fixture)?;

    Ok(EprofOracleEntry::Analysis {
        fixture,
        mode,
        processes,
    })
}

/// Parse the per-process block from the probe line.
///
/// Format: `pid1|calls1|us1|mfa1=c1:t1,...;pid2|...`
/// Empty string -> no processes (empty/nothing_to_analyze case).
fn parse_eprof_processes(block: &str, fixture: &str) -> Result<Vec<EprofOracleProcess>, String> {
    if block.trim().is_empty() {
        return Ok(Vec::new());
    }
    block
        .split(';')
        .map(|proc_str| parse_eprof_process(proc_str.trim(), fixture))
        .collect()
}

fn parse_eprof_process(s: &str, fixture: &str) -> Result<EprofOracleProcess, String> {
    // Format: `pid|calls|us|mfa1=c1:t1,...`
    let mut parts = s.splitn(4, '|');
    let pid = parts
        .next()
        .ok_or_else(|| format!("process entry missing pid in {fixture}: {s:?}"))?
        .to_string();
    let total_calls: u64 = parts
        .next()
        .ok_or_else(|| format!("process entry missing calls in {fixture}: {s:?}"))?
        .parse()
        .map_err(|e| format!("invalid total_calls in {fixture}: {e}"))?;
    let total_us: u64 = parts
        .next()
        .ok_or_else(|| format!("process entry missing us in {fixture}: {s:?}"))?
        .parse()
        .map_err(|e| format!("invalid total_us in {fixture}: {e}"))?;
    let mfa_str = parts.next().unwrap_or("");
    let top_mfa_calls = parse_eprof_mfas(mfa_str, fixture)?;

    Ok(EprofOracleProcess {
        pid,
        total_calls,
        total_us,
        top_mfa_calls,
    })
}

/// Parse `mfa1=c1:t1,mfa2=c2:t2,...` into `Vec<(String, u64, u64)>`.
fn parse_eprof_mfas(s: &str, fixture: &str) -> Result<Vec<(String, u64, u64)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(',')
        .map(|entry| {
            // Split on '=' to get mfa_string and counts.
            // The mfa string itself can contain '=' in theory? No -- atom chars
            // don't include '='. Safe to split on first '='.
            let eq_pos = entry
                .find('=')
                .ok_or_else(|| format!("mfa entry missing '=' in {fixture}: {entry:?}"))?;
            let mfa = entry[..eq_pos].to_string();
            let counts = &entry[eq_pos + 1..];
            // counts: "calls:us"
            let colon_pos = counts
                .find(':')
                .ok_or_else(|| format!("mfa counts missing ':' in {fixture}: {counts:?}"))?;
            let calls: u64 = counts[..colon_pos]
                .parse()
                .map_err(|e| format!("invalid calls in {fixture}: {e}"))?;
            let us: u64 = counts[colon_pos + 1..]
                .parse()
                .map_err(|e| format!("invalid us in {fixture}: {e}"))?;
            Ok((mfa, calls, us))
        })
        .collect()
}
