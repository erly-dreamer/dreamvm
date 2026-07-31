//! Instrument fixtures + oracle (erly-instrument differential oracle)

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// erly-instrument
// ===========================================================================

const INSTRUMENT_FIXTURE_DIR_REL: &str = "crates/erly-instrument/tests/fixtures";
const INSTRUMENT_PROBE_REL: &str = "oracles/instrument/probe.erl";
const INSTRUMENT_ORACLE_REL: &str = "../erly-instrument/tests/fixtures/instrument_oracle.toml";

/// (scenario_name, kind, options-erl-source) tuples driving the
/// fixture-gen escript. The Erlang source for `Options` is spliced
/// directly into the call -- intentional, the values come from this
/// trusted const, never user input.
const INSTRUMENT_FIXTURES: &[(&str, &str, &str)] = &[
    (
        "allocations-default",
        "allocations",
        "#{histogram_start => 128, histogram_width => 18}",
    ),
    (
        "allocations-narrow",
        "allocations",
        "#{histogram_start => 64, histogram_width => 8}",
    ),
    (
        "carriers-default",
        "carriers",
        "#{histogram_start => 512, histogram_width => 14}",
    ),
];

const INSTRUMENT_GEN_ERL: &str = include_str!("../../oracles/instrument/gen.erl");

pub fn gen_instrument_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(INSTRUMENT_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_instrument_fixtures.erl");
    fs::write(&script_path, INSTRUMENT_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    for (scenario, kind, options_src) in INSTRUMENT_FIXTURES {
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
        eprintln!("gen-instrument-fixtures: generating {scenario} ({kind}) ...");
        let status = mise_exec_for_canonical("escript")?
            .arg(&script_path)
            .arg(scenario)
            .arg(kind)
            .arg(options_src)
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
        "gen-instrument-fixtures: wrote {} fixtures to {} (OTP {release})",
        INSTRUMENT_FIXTURES.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum InstrumentOracleEntry {
    #[serde(rename = "instrument_allocations")]
    Allocations {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        // Lower bound -- absolute origin count drifts run-to-run
        // since which NIFs have lazy-loaded varies. Parser is
        // expected to surface at least this many origins.
        origin_count_min: u32,
        // Whether the BIF reported any unscanned bytes. Absolute
        // value drifts; the bool only flips when the scanner had
        // to bail out, which is presence-flag information the
        // parser must round-trip.
        unscanned_seen: bool,
        // Set of distinct block-type atoms observed across all
        // origins. Stable for a given OTP version; new entries
        // appear in nearly every minor release.
        block_types: Vec<String>,
    },
    #[serde(rename = "instrument_carriers")]
    Carriers {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        // Lower bound; absolute carrier count drifts with
        // allocator state at scan time.
        carrier_count_min: u32,
        // Set of allocator atoms observed. For a non-trivial
        // workload on a default OTP build this matches the full
        // alloc_util_allocators set.
        allocator_types: Vec<String>,
        // Block-type atom set extracted from each carrier's
        // per-type Allocations list. By OTP convention these
        // atoms come from the alloc_num_atoms table (allocator
        // names), so they overlap with `allocator_types` by
        // design (see instrument.erl:280 type spec).
        block_types: Vec<String>,
    },
}

pub fn gen_instrument_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();
    let fixtures_dir = workspace_root.join(INSTRUMENT_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(INSTRUMENT_PROBE_REL);
    let output = xtask_dir.join(INSTRUMENT_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    let etf_paths: Vec<PathBuf> = INSTRUMENT_FIXTURES
        .iter()
        .map(|(name, _, _)| fixtures_dir.join(name).join("instrument.etf"))
        .collect();

    for path in &etf_paths {
        if !path.exists() {
            return Err(format!(
                "instrument fixture {} missing; run `cargo xtask gen-instrument-fixtures` first",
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

    let entries: Vec<InstrumentOracleEntry> = etf_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_instrument_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# instrument_oracle.toml -- committed differential oracle for erly-instrument\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-instrument-fixtures\n\
         #   cargo xtask gen-instrument-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/instrument/probe.erl\n\
         # Fixtures:    crates/erly-instrument/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   kind = \"instrument_allocations\":\n\
         #     fixture, histogram_start, histogram_width,\n\
         #     origin_count_min (lower bound; absolute drifts with NIF lazy-load),\n\
         #     unscanned_seen (boolean -- absolute byte value drifts),\n\
         #     block_types (lex-sorted distinct atoms across all origins).\n\
         #   kind = \"instrument_carriers\":\n\
         #     fixture, histogram_start, histogram_width,\n\
         #     carrier_count_min (lower bound; absolute drifts with allocator state),\n\
         #     allocator_types (lex-sorted),\n\
         #     block_types (lex-sorted; per OTP convention these come from the\n\
         #                  alloc_num_atoms table so they overlap with allocator_types).\n\
         #   The probe also asserts every histogram tuple in a fixture has the same\n\
         #   width; mismatches raise rather than silently sample one slot.\n\
         #   Counter / size VALUES are not compared.\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-instrument-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

fn parse_instrument_oracle_line(path: &Path, line: &str) -> Result<InstrumentOracleEntry, String> {
    let parts: Vec<&str> = line.splitn(7, '\t').collect();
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

    if parts.len() < 7 {
        return Err(format!(
            "instrument probe line missing columns for {}: {line:?}",
            path.display()
        ));
    }

    let histogram_start: u64 = parts[2].parse().map_err(|e| {
        format!(
            "histogram_start parse for {}: {e} -- value was {:?}",
            path.display(),
            parts[2]
        )
    })?;
    let histogram_width: u32 = parts[3].parse().map_err(|e| {
        format!(
            "histogram_width parse for {}: {e} -- value was {:?}",
            path.display(),
            parts[3]
        )
    })?;
    let count_field: u32 = parts[4].parse().map_err(|e| {
        format!(
            "count parse for {}: {e} -- value was {:?}",
            path.display(),
            parts[4]
        )
    })?;

    let split_atoms = |s: &str| -> Vec<String> {
        if s.is_empty() {
            Vec::new()
        } else {
            s.split(',').map(|x| x.to_string()).collect()
        }
    };

    match parts[1] {
        "instrument_allocations" => {
            let unscanned_seen = match parts[5] {
                "true" => true,
                "false" => false,
                other => {
                    return Err(format!(
                        "unscanned_seen parse for {}: not true/false -- value was {other:?}",
                        path.display(),
                    ));
                }
            };
            Ok(InstrumentOracleEntry::Allocations {
                fixture,
                histogram_start,
                histogram_width,
                origin_count_min: count_field,
                unscanned_seen,
                block_types: split_atoms(parts[6]),
            })
        }
        "instrument_carriers" => Ok(InstrumentOracleEntry::Carriers {
            fixture,
            histogram_start,
            histogram_width,
            carrier_count_min: count_field,
            allocator_types: split_atoms(parts[5]),
            block_types: split_atoms(parts[6]),
        }),
        other => Err(format!(
            "unrecognised instrument probe kind for {}: {other:?}",
            path.display()
        )),
    }
}
