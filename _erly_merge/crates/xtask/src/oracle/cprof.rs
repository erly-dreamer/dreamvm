//! cprof fixtures + oracle (erly-cprof differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// gen-cprof-fixtures / gen-cprof-oracle
// ===========================================================================

const CPROF_FIXTURE_DIR_REL: &str = "crates/erly-cprof/tests/fixtures";
const CPROF_PROBE_REL: &str = "oracles/cprof/probe.erl";
const CPROF_ORACLE_REL: &str = "../erly-cprof/tests/fixtures/cprof_oracle.toml";

const CPROF_FIXTURE_NAMES: &[&str] = &["typical-analyse-1", "single-module", "empty"];

/// Erlang escript that drives cprof to produce ETF fixture files.
///
/// Invoked as: `escript <script> <scenario> <dest_dir>`
///
/// For each scenario the escript:
///   1. Runs the workload under cprof.
///   2. Calls `cprof:analyse(0)` (Limit=0 keeps all functions).
///   3. Writes `term_to_binary(Result)` to `<dest_dir>/cprof.etf`.
///
/// The probe (`probe.erl`) later decodes those bytes via `binary_to_term/1`
/// to produce the oracle TOML. No separate `oracle.term` is needed:
/// the .etf file IS the cprof output term.
const CPROF_GEN_ERL: &str = include_str!("../../oracles/cprof/gen.erl");

pub fn gen_cprof_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(CPROF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_cprof_fixtures.erl");
    fs::write(&script_path, CPROF_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    // (scenario atom name, directory name)
    let scenarios: &[(&str, &str)] = &[
        ("typical-analyse-1", "typical-analyse-1"),
        ("single-module", "single-module"),
        ("empty", "empty"),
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
        eprintln!("gen-cprof-fixtures: generating {scenario} -> {dirname} ...");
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
        "gen-cprof-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum CprofOracleEntry {
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        total_call_count: u64,
        modules: Vec<CprofOracleModule>,
    },
}

#[derive(Serialize)]
struct CprofOracleModule {
    module: String,
    mod_call_count: u64,
    top_funcs: Vec<(String, u64)>,
}

pub fn gen_cprof_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(CPROF_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(CPROF_PROBE_REL);
    let output = xtask_dir.join(CPROF_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    // The probe reads cprof.etf paths (one per fixture directory).
    let etf_paths: Vec<PathBuf> = CPROF_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("cprof.etf"))
        .collect();

    for path in &etf_paths {
        if !path.exists() {
            return Err(format!(
                "cprof fixture {} missing; run `cargo xtask gen-cprof-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = etf_paths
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

    let entries: Vec<CprofOracleEntry> = etf_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_cprof_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# cprof_oracle.toml -- committed differential oracle for erly-cprof\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cprof-fixtures\n\
         #   cargo xtask gen-cprof-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/cprof/probe.erl\n\
         # Fixtures:    crates/erly-cprof/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"analysis\" -- one per fixture; fields:\n\
         #     fixture, total_call_count,\n\
         #     modules: list of {{module, mod_call_count, top_funcs}}\n\
         #       top_funcs: top 20 functions by call count, lex-sorted,\n\
         #                  each entry is [mfa_string, call_count]\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-cprof-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_cprof_oracle_line(etf_path: &Path, line: &str) -> Result<CprofOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            etf_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", etf_path.display()));
    }
    // Fixture name is the parent directory's basename.
    let fixture = etf_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "analysis" || parts.len() < 4 {
        return Err(format!(
            "unrecognised cprof probe line for {}: {line:?}",
            etf_path.display()
        ));
    }

    let total_call_count: u64 = parts[2]
        .parse()
        .map_err(|e| format!("invalid total_call_count in {fixture}: {e}"))?;
    let mod_block = parts[3];

    let modules = parse_cprof_modules(mod_block, &fixture)?;

    Ok(CprofOracleEntry::Analysis {
        fixture,
        total_call_count,
        modules,
    })
}

/// Parse the per-module block from the probe line.
///
/// Format: `mod1|count1|mfa1=c1,...;mod2|count2|...`
/// Empty string -> no modules (empty case).
fn parse_cprof_modules(block: &str, fixture: &str) -> Result<Vec<CprofOracleModule>, String> {
    if block.trim().is_empty() {
        return Ok(Vec::new());
    }
    block
        .split(';')
        .map(|mod_str| parse_cprof_module(mod_str.trim(), fixture))
        .collect()
}

fn parse_cprof_module(s: &str, fixture: &str) -> Result<CprofOracleModule, String> {
    // Format: `module|mod_call_count|mfa1=c1,...`
    let mut parts = s.splitn(3, '|');
    let module = parts
        .next()
        .ok_or_else(|| format!("module entry missing name in {fixture}: {s:?}"))?
        .to_string();
    let mod_call_count: u64 = parts
        .next()
        .ok_or_else(|| format!("module entry missing count in {fixture}: {s:?}"))?
        .parse()
        .map_err(|e| format!("invalid mod_call_count in {fixture}: {e}"))?;
    let func_str = parts.next().unwrap_or("");
    let top_funcs = parse_cprof_funcs(func_str, fixture)?;

    Ok(CprofOracleModule {
        module,
        mod_call_count,
        top_funcs,
    })
}

/// Parse `mfa1=c1,mfa2=c2,...` into `Vec<(String, u64)>`.
fn parse_cprof_funcs(s: &str, fixture: &str) -> Result<Vec<(String, u64)>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(',')
        .map(|entry| {
            // mfa_string=count
            let eq_pos = entry
                .find('=')
                .ok_or_else(|| format!("func entry missing '=' in {fixture}: {entry:?}"))?;
            let mfa = entry[..eq_pos].to_string();
            let count: u64 = entry[eq_pos + 1..]
                .parse()
                .map_err(|e| format!("invalid func count in {fixture}: {e}"))?;
            Ok((mfa, count))
        })
        .collect()
}
