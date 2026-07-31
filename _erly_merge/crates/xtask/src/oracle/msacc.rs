//! msacc fixtures + oracle (erly-msacc differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// gen-msacc-fixtures / gen-msacc-oracle
// ===========================================================================

const MSACC_FIXTURE_DIR_REL: &str = "crates/erly-msacc/tests/fixtures";
const MSACC_PROBE_REL: &str = "oracles/msacc/probe.erl";
const MSACC_ORACLE_REL: &str = "../erly-msacc/tests/fixtures/msacc_oracle.toml";

const MSACC_FIXTURE_NAMES: &[&str] = &["typical-data", "typical-stats"];

const MSACC_GEN_ERL: &str = include_str!("../../oracles/msacc/gen.erl");

pub fn gen_msacc_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(MSACC_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_msacc_fixtures.erl");
    fs::write(&script_path, MSACC_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    for scenario in MSACC_FIXTURE_NAMES {
        let dest_dir = fixtures_dest.join(scenario);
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
        eprintln!("gen-msacc-fixtures: generating {scenario} ...");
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
        "gen-msacc-fixtures: wrote {} fixtures to {} (OTP {release})",
        MSACC_FIXTURE_NAMES.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum MsaccOracleEntry {
    #[serde(rename = "msacc")]
    Msacc {
        fixture: String,
        msacc_kind: String,
        thread_count: u32,
        type_histogram: Vec<(String, u32)>,
        state_keys: Vec<String>,
    },
}

pub fn gen_msacc_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(MSACC_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(MSACC_PROBE_REL);
    let output = xtask_dir.join(MSACC_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    let etf_paths: Vec<PathBuf> = MSACC_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("msacc.etf"))
        .collect();

    for path in &etf_paths {
        if !path.exists() {
            return Err(format!(
                "msacc fixture {} missing; run `cargo xtask gen-msacc-fixtures` first",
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

    let entries: Vec<MsaccOracleEntry> = etf_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_msacc_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# msacc_oracle.toml -- committed differential oracle for erly-msacc\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-msacc-fixtures\n\
         #   cargo xtask gen-msacc-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/msacc/probe.erl\n\
         # Fixtures:    crates/erly-msacc/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"msacc\" -- one per fixture; fields:\n\
         #     fixture, msacc_kind (data|stats), thread_count,\n\
         #     type_histogram: [(thread_type, count)] lex-sorted,\n\
         #     state_keys: distinct state atoms across all threads,\n\
         #                 lex-sorted.\n\
         #   Counter VALUES are not compared (run-to-run drift); the\n\
         #   oracle compares structural shape only.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-msacc-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_msacc_oracle_line(path: &Path, line: &str) -> Result<MsaccOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(6, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe line too short for {}: {line:?}",
            path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {}: {rest}", path.display()));
    }
    let fixture = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    if parts[1] != "msacc" || parts.len() < 6 {
        return Err(format!(
            "unrecognised msacc probe line for {}: {line:?}",
            path.display()
        ));
    }

    let msacc_kind = parts[2].to_string();
    let thread_count: u32 = parts[3].parse().map_err(|e| {
        format!(
            "thread_count parse for {}: {} -- value was {:?}",
            path.display(),
            e,
            parts[3]
        )
    })?;

    let type_histogram = if parts[4].is_empty() {
        Vec::new()
    } else {
        parts[4]
            .split(',')
            .map(|piece| {
                let mut it = piece.splitn(2, ':');
                let t = it
                    .next()
                    .ok_or_else(|| format!("type_histogram piece missing label: {piece:?}"))?;
                let n_str = it
                    .next()
                    .ok_or_else(|| format!("type_histogram piece missing count: {piece:?}"))?;
                let n: u32 = n_str
                    .parse()
                    .map_err(|e| format!("type_histogram count parse for {piece:?}: {e}"))?;
                Ok::<_, String>((t.to_string(), n))
            })
            .collect::<Result<_, _>>()?
    };

    let state_keys = if parts[5].is_empty() {
        Vec::new()
    } else {
        parts[5].split(',').map(|s| s.to_string()).collect()
    };

    Ok(MsaccOracleEntry::Msacc {
        fixture,
        msacc_kind,
        thread_count,
        type_histogram,
        state_keys,
    })
}
