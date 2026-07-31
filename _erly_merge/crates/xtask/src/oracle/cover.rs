//! Cover fixtures + oracle (erly-cover differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// gen-cover-fixtures / gen-cover-oracle
// ===========================================================================

const COVER_FIXTURE_DIR_REL: &str = "crates/erly-cover/tests/fixtures";
const COVER_PROBE_REL: &str = "oracles/cover/probe.erl";
const COVER_ORACLE_REL: &str = "../erly-cover/tests/fixtures/cover_oracle.toml";

const COVER_FIXTURE_NAMES: &[&str] = &["empty", "single-module", "multi-module"];

/// Erlang escript that drives `cover` to produce `.coverdata` fixture
/// files. Invoked once per scenario.
///
/// For each scenario the escript:
///   1. Writes one or more `.erl` source files to the destination dir.
///   2. `cover:start()`, `cover:compile/1` on each source.
///   3. Runs a deterministic workload that fires bumps at known
///      counts.
///   4. `cover:export/1` to `<dest>/cover.coverdata`.
///
/// The `empty` scenario calls `cover:start()` with no compiled
/// modules and exports immediately -- expected output is a 0-byte
/// file.
const COVER_GEN_ERL: &str = include_str!("../../oracles/cover/gen.erl");

pub fn gen_cover_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(COVER_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_cover_fixtures.erl");
    fs::write(&script_path, COVER_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    for scenario in COVER_FIXTURE_NAMES {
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
        eprintln!("gen-cover-fixtures: generating {scenario} ...");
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
        "gen-cover-fixtures: wrote {} fixtures to {} (OTP {release})",
        COVER_FIXTURE_NAMES.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum CoverOracleEntry {
    #[serde(rename = "cover")]
    Cover {
        fixture: String,
        bump_count: u64,
        bumps: Vec<CoverOracleBump>,
    },
}

#[derive(Serialize)]
struct CoverOracleBump {
    module: String,
    function: String,
    arity: u32,
    clause: u32,
    line: u32,
    count: u64,
}

pub fn gen_cover_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(COVER_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(COVER_PROBE_REL);
    let output = xtask_dir.join(COVER_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    let coverdata_paths: Vec<PathBuf> = COVER_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("cover.coverdata"))
        .collect();

    for path in &coverdata_paths {
        if !path.exists() {
            return Err(format!(
                "cover fixture {} missing; run `cargo xtask gen-cover-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = coverdata_paths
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

    let entries: Vec<CoverOracleEntry> = coverdata_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_cover_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# cover_oracle.toml -- committed differential oracle for erly-cover\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cover-fixtures\n\
         #   cargo xtask gen-cover-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/cover/probe.erl\n\
         # Fixtures:    crates/erly-cover/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"cover\" -- one per fixture; fields:\n\
         #     fixture, bump_count,\n\
         #     bumps: list of {{module, function, arity, clause, line, count}}\n\
         #     bumps are sorted lex by (module, function, arity, clause, line)\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-cover-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_cover_oracle_line(path: &Path, line: &str) -> Result<CoverOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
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

    if parts[1] != "cover" || parts.len() < 4 {
        return Err(format!(
            "unrecognised cover probe line for {}: {line:?}",
            path.display()
        ));
    }

    let bump_count: u64 = parts[2].parse().map_err(|e| {
        format!(
            "bump count parse for {}: {} -- value was {:?}",
            path.display(),
            e,
            parts[2]
        )
    })?;

    let bumps_block = parts[3];
    let bumps = if bumps_block.is_empty() {
        Vec::new()
    } else {
        bumps_block
            .split(';')
            .map(|piece| parse_cover_bump_piece(path, piece))
            .collect::<Result<_, _>>()?
    };

    if bumps.len() as u64 != bump_count {
        return Err(format!(
            "bump_count mismatch for {}: declared {} but parsed {}",
            path.display(),
            bump_count,
            bumps.len()
        ));
    }

    Ok(CoverOracleEntry::Cover {
        fixture,
        bump_count,
        bumps,
    })
}

fn parse_cover_bump_piece(path: &Path, piece: &str) -> Result<CoverOracleBump, String> {
    let fields: Vec<&str> = piece.split('|').collect();
    if fields.len() != 6 {
        return Err(format!(
            "bump piece {:?} for {} has {} fields, expected 6",
            piece,
            path.display(),
            fields.len()
        ));
    }
    let parse_u32 = |s: &str, name: &str| -> Result<u32, String> {
        s.parse().map_err(|e| {
            format!(
                "bump.{name} parse for {}: {} -- value was {:?}",
                path.display(),
                e,
                s
            )
        })
    };
    let parse_u64 = |s: &str, name: &str| -> Result<u64, String> {
        s.parse().map_err(|e| {
            format!(
                "bump.{name} parse for {}: {} -- value was {:?}",
                path.display(),
                e,
                s
            )
        })
    };
    Ok(CoverOracleBump {
        module: fields[0].to_string(),
        function: fields[1].to_string(),
        arity: parse_u32(fields[2], "arity")?,
        clause: parse_u32(fields[3], "clause")?,
        line: parse_u32(fields[4], "line")?,
        count: parse_u64(fields[5], "count")?,
    })
}
