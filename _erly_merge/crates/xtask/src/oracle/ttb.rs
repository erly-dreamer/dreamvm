//! TTB fixtures + oracle (erly-ttb differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// TTB fixtures + oracle (erly-ttb differential oracle)
// ===========================================================================

const TTB_FIXTURE_DIR_REL: &str = "crates/erly-ttb/tests/fixtures";
const TTB_PROBE_REL: &str = "oracles/ttb/probe.erl";
const TTB_ORACLE_REL: &str = "../erly-ttb/tests/fixtures/ttb_oracle.toml";

const TTB_FIXTURE_NAMES: &[&str] = &["single-node-typical"];

/// Erlang escript that drives ttb to produce a session directory
/// at the given destination path.
const TTB_GEN_ERL: &str = include_str!("../../oracles/ttb/gen.erl");

pub fn gen_ttb_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(TTB_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_ttb_fixtures.erl");
    fs::write(&script_path, TTB_GEN_ERL).map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[("single_node_typical", "single-node-typical")];

    for (scenario, dirname) in scenarios {
        let dest = fixtures_dest.join(dirname);
        if dest.exists() {
            fs::remove_dir_all(&dest)
                .map_err(|e| format!("removing prior {}: {e}", dest.display()))?;
        }
        fs::create_dir_all(&dest).map_err(|e| format!("creating {}: {e}", dest.display()))?;
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {dest:?}"))?
            .to_string();
        eprintln!("gen-ttb-fixtures: generating {scenario} -> {dirname} ...");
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
        "gen-ttb-fixtures: wrote {} directories to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum TtbOracleEntry {
    #[serde(rename = "session")]
    Session {
        fixture: String,
        node_count: u32,
        event_count: u32,
        events_hex: Vec<String>,
    },
}

pub fn gen_ttb_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(TTB_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(TTB_PROBE_REL);
    let output = xtask_dir.join(TTB_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;
    let fixture_paths: Vec<PathBuf> = TTB_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();
    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "ttb fixture {} missing; run `cargo xtask gen-ttb-fixtures` first",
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
    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<TtbOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_ttb_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# ttb_oracle.toml -- committed differential oracle for erly-ttb\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-ttb-fixtures\n\
         #   cargo xtask gen-ttb-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/ttb/probe.erl\n\
         # Fixtures:    crates/erly-ttb/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"session\" -- one per fixture; fields:\n\
         #     fixture, node_count, event_count,\n\
         #     events_hex (term_to_binary per event, hex, sorted).\n\
         #\n\
         # Note: events_hex carries the literal node atom\n\
         # (`erly_ttb_fixture@<host>`), so regenerating on a\n\
         # different host produces a diff. The committed bytes\n\
         # always validate; the oracle test asserts node count\n\
         # and event count and treats events_hex as forensic-\n\
         # visibility metadata.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-ttb-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_ttb_oracle_line(fixture_path: &Path, line: &str) -> Result<TtbOracleEntry, String> {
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
    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();
    if parts[1] != "session" || parts.len() < 5 {
        return Err(format!(
            "unrecognised ttb probe line for {}: {line:?}",
            fixture_path.display()
        ));
    }
    let node_count: u32 = parts[2]
        .parse()
        .map_err(|e| format!("node_count for {fixture}: {e}"))?;
    let event_count: u32 = parts[3]
        .parse()
        .map_err(|e| format!("event_count for {fixture}: {e}"))?;
    let mut events_hex: Vec<String> = if parts[4].is_empty() {
        Vec::new()
    } else {
        parts[4].split(',').map(|s| s.trim().to_string()).collect()
    };
    events_hex.sort();
    Ok(TtbOracleEntry::Session {
        fixture,
        node_count,
        event_count,
        events_hex,
    })
}
