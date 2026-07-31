//! Disk-log fixtures + oracle (erly-disk-log differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// disk_log fixtures + oracle (erly-disk-log differential oracle)
// ===========================================================================
//
// Two commands:
//
//   gen-disk-log-fixtures -- runs `erl -noshell` to produce four fixtures:
//                            halt-typical.log, mnesia-dcl-typical.DCL,
//                            wrap-typical.1 / wrap-typical.idx /
//                            wrap-typical.siz. (.idx and .siz are produced
//                            as part of the wrap-log fixture.)
//   gen-disk-log-oracle   -- runs oracles/disk-log/probe.erl over every
//                            fixture and writes disk_log_oracle.toml.
//
// Probe output schemas vary by extension; see oracles/disk-log/probe.erl.

const DISK_LOG_FIXTURE_DIR_REL: &str = "crates/erly-disk-log/tests/fixtures";
const DISK_LOG_PROBE_REL: &str = "oracles/disk-log/probe.erl";
const DISK_LOG_ORACLE_REL: &str = "../erly-disk-log/tests/fixtures/disk_log_oracle.toml";

/// Fixture filenames in deterministic order. The probe consumes
/// the same list so each oracle entry's per-fixture index lines
/// up with the input.
const DISK_LOG_FIXTURE_NAMES: &[&str] = &[
    "halt-typical.log",
    "mnesia-dcl-typical.DCL",
    // All three wrap-log segments are oracle-covered so wrap-roll
    // behaviour (segment 1 -> 2 -> 3) is pinned per-segment, not
    // only on the first.
    "wrap-typical.1",
    "wrap-typical.2",
    "wrap-typical.3",
    "wrap-typical.idx",
    "wrap-typical.siz",
];

/// Erlang escript source that produces the fixtures. `argv[0]`
/// selects the scenario; `argv[1]` is the destination directory.
const DISK_LOG_GEN_ERL: &str = include_str!("../../oracles/disk-log/gen.erl");

/// Generate all disk_log fixture files.
pub fn gen_disk_log_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(DISK_LOG_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_disk_log_fixtures.erl");
    fs::write(&script_path, DISK_LOG_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let dest_str = fixtures_dest
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 dest path: {:?}", fixtures_dest))?
        .to_string();

    let scenarios = ["halt_typical", "mnesia_dcl_typical", "wrap_typical"];
    for scenario in &scenarios {
        eprintln!("gen-disk-log-fixtures: generating {scenario} ...");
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
        "gen-disk-log-fixtures: wrote fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum DiskLogOracleEntry {
    #[serde(rename = "log")]
    Log {
        fixture: String,
        status: String,
        entry_count: u32,
        entries_hex: Vec<String>,
    },
    #[serde(rename = "idx")]
    Idx {
        fixture: String,
        version: u8,
        cur_file: u32,
        file_counters: Vec<u64>,
    },
    #[serde(rename = "siz")]
    Siz {
        fixture: String,
        version: u8,
        max_size: u64,
        max_files: u32,
    },
}

/// Regenerate the erly-disk-log differential oracle.
pub fn gen_disk_log_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(DISK_LOG_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(DISK_LOG_PROBE_REL);
    let output = xtask_dir.join(DISK_LOG_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = DISK_LOG_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "disk_log fixture {} missing; run `cargo xtask gen-disk-log-fixtures` first",
                path.display()
            ));
        }
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<DiskLogOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_disk_log_oracle_line(p, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# disk_log_oracle.toml -- committed differential oracle for erly-disk-log\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-disk-log-fixtures\n\
         #   cargo xtask gen-disk-log-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/disk-log/probe.erl\n\
         # Fixtures:    crates/erly-disk-log/tests/fixtures/\n\
         #\n\
         # Schema is per-entry-tagged via `kind`:\n\
         #   kind = \"log\"  -- segment file (halt or wrap segment); fields:\n\
         #     fixture, status (\"closed\" / \"opened\"), entry_count,\n\
         #     entries_hex (term_to_binary(Term) per entry, hex, sorted lex).\n\
         #   kind = \"idx\"  -- wrap-log index sidecar; fields:\n\
         #     fixture, version (0/1/2), cur_file, file_counters.\n\
         #   kind = \"siz\"  -- wrap-log size sidecar; fields:\n\
         #     fixture, version (1/2), max_size, max_files.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-disk-log-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_disk_log_oracle_line(
    fixture_path: &Path,
    line: &str,
) -> Result<DiskLogOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "probe output for {} too short: {line:?}",
            fixture_path.display()
        ));
    }
    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!(
            "probe error for {}: {}",
            fixture_path.display(),
            rest.trim()
        ));
    }
    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    match parts[1] {
        "log" if parts.len() >= 5 => {
            let status = parts[2].to_string();
            let entry_count: u32 = parts[3]
                .parse()
                .map_err(|e| format!("entry_count parse for {fixture}: {e}"))?;
            let mut entries_hex: Vec<String> = if parts[4].is_empty() {
                vec![]
            } else {
                parts[4].split(',').map(|s| s.trim().to_string()).collect()
            };
            entries_hex.sort();
            Ok(DiskLogOracleEntry::Log {
                fixture,
                status,
                entry_count,
                entries_hex,
            })
        }
        "idx" if parts.len() >= 5 => {
            let version: u8 = parts[2]
                .parse()
                .map_err(|e| format!("idx version for {fixture}: {e}"))?;
            let cur_file: u32 = parts[3]
                .parse()
                .map_err(|e| format!("idx cur_file for {fixture}: {e}"))?;
            let file_counters: Vec<u64> = if parts[4].is_empty() {
                vec![]
            } else {
                parts[4]
                    .split(',')
                    .map(|s| {
                        s.trim()
                            .parse::<u64>()
                            .map_err(|e| format!("idx counter for {fixture}: {e}"))
                    })
                    .collect::<Result<_, _>>()?
            };
            Ok(DiskLogOracleEntry::Idx {
                fixture,
                version,
                cur_file,
                file_counters,
            })
        }
        "siz" if parts.len() >= 5 => {
            let version: u8 = parts[2]
                .parse()
                .map_err(|e| format!("siz version for {fixture}: {e}"))?;
            let max_size: u64 = parts[3]
                .parse()
                .map_err(|e| format!("siz max_size for {fixture}: {e}"))?;
            let max_files: u32 = parts[4]
                .parse()
                .map_err(|e| format!("siz max_files for {fixture}: {e}"))?;
            Ok(DiskLogOracleEntry::Siz {
                fixture,
                version,
                max_size,
                max_files,
            })
        }
        kind => Err(format!(
            "unrecognised oracle line kind {kind:?} for {}: {line:?}",
            fixture_path.display()
        )),
    }
}
