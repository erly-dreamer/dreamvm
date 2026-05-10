//! DETS fixtures + oracle (rizer-dets differential oracle)
//!
//! Two commands, one consumer-facing flow:
//!
//!   gen-dets-fixtures -- runs `erl -noshell` to produce three .dets files
//!                         (set, bag, duplicate_bag) under
//!                         crates/rizer-dets/tests/fixtures/.
//!   gen-dets-oracle   -- runs oracles/dets/probe.erl over those fixtures
//!                         and writes dets_oracle.toml.
//!
//! Each fixture is built from a small deterministic dataset so the oracle
//! regenerates byte-identically on the pinned OTP toolchain. The probe
//! emits per-fixture: type, keypos, no_objects, no_keys, and a sorted list
//! of `term_to_binary(Object)` hex strings. The Rust side encodes its own
//! decoded objects via rizer_etf::encode_with_prefix and asserts the sorted
//! hex sequences match. See ADR 0008.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::shared::{otp_release, render_body, run_probe, write_oracle_file, xtask_dir};

const DETS_FIXTURE_DIR_REL: &str = "crates/rizer-dets/tests/fixtures";
const DETS_PROBE_REL: &str = "oracles/dets/probe.erl";
const DETS_ORACLE_REL: &str = "../rizer-dets/tests/fixtures/dets_oracle.toml";
const DETS_FIXTURE_NAMES: &[&str] = &[
    "set-typical.dets",
    "bag-typical.dets",
    "duplicate-bag-typical.dets",
];

/// Erlang escript source that produces one fixture .dets file per
/// invocation. Argv[0] selects the scenario; argv[1] is the output path.
const DETS_GEN_ERL: &str = include_str!("../../oracles/dets/gen.erl");

/// Generate all three DETS fixture files.
pub fn gen_dets_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(DETS_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_dets_fixtures.erl");
    fs::write(&script_path, DETS_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("set_typical", "set-typical.dets"),
        ("bag_typical", "bag-typical.dets"),
        ("duplicate_bag_typical", "duplicate-bag-typical.dets"),
    ];

    for (scenario, filename) in scenarios {
        eprintln!("gen-dets-fixtures: generating {filename} ...");
        let dest = fixtures_dest.join(filename);
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {:?}", dest))?
            .to_string();

        let status = Command::new("escript")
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
        if !dest.exists() {
            return Err(format!(
                "escript did not produce fixture at {}",
                dest.display()
            ));
        }
        eprintln!("  wrote {}", dest.display());
    }

    eprintln!(
        "gen-dets-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display()
    );
    Ok(())
}

#[derive(Serialize)]
struct DetsOracleEntry {
    fixture: String,
    table_type: String,
    keypos: u32,
    no_objects: u32,
    no_keys: u32,
    /// term_to_binary(Object) for each active object, hex-encoded,
    /// sorted lexicographically.
    objects_hex: Vec<String>,
}

/// Regenerate the rizer-dets differential oracle.
pub fn gen_dets_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(DETS_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(DETS_PROBE_REL);
    let output = xtask_dir.join(DETS_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = DETS_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "DETS fixture {} missing; run `cargo xtask gen-dets-fixtures` first",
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

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<DetsOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_dets_oracle_line(p, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# dets_oracle.toml -- committed differential oracle for rizer-dets\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-dets-fixtures\n\
         #   cargo xtask gen-dets-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/dets/probe.erl\n\
         # Fixtures:    crates/rizer-dets/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture     -- fixture filename\n\
         #   table_type  -- \"set\" / \"bag\" / \"duplicate_bag\"\n\
         #   keypos      -- 1-indexed key position within stored tuples\n\
         #   no_objects  -- header.size value\n\
         #   no_keys     -- header.no_keys value\n\
         #   objects_hex -- term_to_binary(Object) per object, hex-encoded,\n\
         #                  sorted lexicographically. Rust encodes its own\n\
         #                  decoded objects via rizer_etf::encode_with_prefix\n\
         #                  and asserts the sorted hex sequences match.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-dets-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one tab-separated oracle line:
///   fixture\ttype\tkeypos\tno_objects\tno_keys\thex1,hex2,...
fn parse_dets_oracle_line(fixture_path: &Path, line: &str) -> Result<DetsOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 6 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=6: {line:?}",
            fixture_path.display(),
            parts.len()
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

    let table_type = parts[1].to_string();
    let keypos: u32 = parts[2]
        .parse()
        .map_err(|e| format!("keypos parse error for {fixture}: {e}"))?;
    let no_objects: u32 = parts[3]
        .parse()
        .map_err(|e| format!("no_objects parse error for {fixture}: {e}"))?;
    let no_keys: u32 = parts[4]
        .parse()
        .map_err(|e| format!("no_keys parse error for {fixture}: {e}"))?;

    let mut objects_hex: Vec<String> = if parts[5].is_empty() {
        vec![]
    } else {
        parts[5].split(',').map(|s| s.trim().to_string()).collect()
    };
    // Probe emits sorted; re-sort defensively so a future probe-side
    // ordering change does not silently break the test.
    objects_hex.sort();

    Ok(DetsOracleEntry {
        fixture,
        table_type,
        keypos,
        no_objects,
        no_keys,
        objects_hex,
    })
}
