//! ETS snapshot fixtures + oracle (erly-ets-snapshot differential oracle)

use std::fs;

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

// ===========================================================================
// gen-ets-snapshot-fixtures / gen-ets-snapshot-oracle
// ===========================================================================
//
// Two commands:
//
//   gen-ets-snapshot-fixtures -- runs an escript that calls ets:new +
//                                ets:insert + ets:tab2file for five
//                                curated scenarios, writing each
//                                snapshot.ets into a named subdirectory.
//   gen-ets-snapshot-oracle   -- runs oracles/ets-snapshot/probe.erl over
//                                each fixture and writes ets_oracle.toml.

const ETS_SNAPSHOT_FIXTURE_DIR_REL: &str = "crates/erly-ets-snapshot/tests/fixtures";
const ETS_SNAPSHOT_PROBE_REL: &str = "oracles/ets-snapshot/probe.erl";
const ETS_SNAPSHOT_ORACLE_REL: &str = "../erly-ets-snapshot/tests/fixtures/ets_oracle.toml";

/// Fixture scenario directory names. Each maps to a `<name>/snapshot.ets` file.
const ETS_SNAPSHOT_FIXTURE_NAMES: &[&str] = &[
    "set-typical",
    "ordered-set-typical",
    "bag-typical",
    "empty-set",
    "named-table",
];

/// Erlang escript that generates the five ETS snapshot fixtures.
///
/// Invoked as: `escript <script> <scenario> <dest_dir>`
///
/// Each scenario:
///   1. Creates a new ETS table with `ets:new/2`.
///   2. Inserts deterministic rows with `ets:insert/2`.
///   3. Dumps to `<dest_dir>/snapshot.ets` with `ets:tab2file/3`.
///
/// All table data is deterministic -- no random keys, no time-of-day
/// values. Named tables use stable atoms; unnamed tables are referenced
/// only by the `tid()` returned by `ets:new/2`, so the `id` field in
/// the header will differ across regenerations (it is a reference) but
/// all other fields are stable.
const ETS_SNAPSHOT_GEN_ERL: &str = include_str!("../../oracles/ets-snapshot/gen.erl");

/// Generate all five ETS snapshot fixture files.
pub fn gen_ets_snapshot_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(ETS_SNAPSHOT_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let script_path = tmpdir.path().join("gen_ets_snapshot_fixtures.erl");
    fs::write(&script_path, ETS_SNAPSHOT_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    // (scenario atom name, directory name)
    let scenarios: &[(&str, &str)] = &[
        ("set_typical", "set-typical"),
        ("ordered_set_typical", "ordered-set-typical"),
        ("bag_typical", "bag-typical"),
        ("empty_set", "empty-set"),
        ("named_table", "named-table"),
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

        eprintln!("gen-ets-snapshot-fixtures: generating {scenario} -> {dirname} ...");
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
        let ets_file = dest_dir.join("snapshot.ets");
        if !ets_file.exists() {
            return Err(format!(
                "escript did not produce snapshot.ets for {scenario} at {}",
                ets_file.display()
            ));
        }
        eprintln!("  wrote {}", ets_file.display());
    }

    eprintln!(
        "gen-ets-snapshot-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display(),
    );
    Ok(())
}

#[derive(Serialize)]
struct EtsSnapshotOracleEntry {
    fixture: String,
    name: String,
    kind: String,
    protection: String,
    named_table: bool,
    keypos: u32,
    size: u64,
    major_version: u32,
    minor_version: u32,
    extended_info: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailer_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailer_md5_hex: Option<String>,
}

/// Regenerate the erly-ets-snapshot differential oracle.
pub fn gen_ets_snapshot_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(ETS_SNAPSHOT_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(ETS_SNAPSHOT_PROBE_REL);
    let output = xtask_dir.join(ETS_SNAPSHOT_ORACLE_REL);

    if !probe.exists() {
        return Err(format!("probe not found at {}", probe.display()));
    }

    let release = otp_release()?;

    // Each fixture is a directory containing snapshot.ets.
    let fixture_paths: Vec<std::path::PathBuf> = ETS_SNAPSHOT_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name).join("snapshot.ets"))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "ETS snapshot fixture {} missing; run `cargo xtask gen-ets-snapshot-fixtures` first",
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

    let entries: Vec<EtsSnapshotOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_ets_snapshot_oracle_line(p, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# ets_oracle.toml -- committed differential oracle for erly-ets-snapshot\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-ets-snapshot-fixtures\n\
         #   cargo xtask gen-ets-snapshot-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/ets-snapshot/probe.erl\n\
         # Fixtures:    crates/erly-ets-snapshot/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture        -- fixture directory name\n\
         #   name           -- table name atom string\n\
         #   kind           -- \"set\" | \"bag\" | \"duplicate_bag\" | \"ordered_set\"\n\
         #   protection     -- \"public\" | \"protected\" | \"private\"\n\
         #   named_table    -- true | false\n\
         #   keypos         -- 1-based key position\n\
         #   size           -- object count at dump start\n\
         #   major_version  -- file format major version\n\
         #   minor_version  -- file format minor version\n\
         #   extended_info  -- list of \"object_count\" / \"md5sum\" strings\n\
         #   trailer_count  -- count from trailer (optional)\n\
         #   trailer_md5_hex -- md5 hex from trailer (optional)\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-ets-snapshot-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one TSV line from the ets-snapshot probe into an oracle entry.
///
/// Format:
///   fixture\tname\tkind\tprotection\tnamed_table\tkeypos\tsize\tmajor\tminor\textended_info\ttrailer_count\ttrailer_md5_hex
fn parse_ets_snapshot_oracle_line(
    fixture_path: &std::path::Path,
    line: &str,
) -> Result<EtsSnapshotOracleEntry, String> {
    let fixture = fixture_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 12 {
        return Err(format!(
            "probe output for {fixture} has {} fields, expected 12: {line:?}",
            parts.len()
        ));
    }

    if let Some(rest) = parts[1].strip_prefix("error:") {
        return Err(format!("probe error for {fixture}: {rest}"));
    }

    let name = parts[1].to_string();
    let kind = parts[2].to_string();
    let protection = parts[3].to_string();
    let named_table: bool = parts[4] == "true";
    let keypos: u32 = parts[5]
        .parse()
        .map_err(|e| format!("keypos parse error for {fixture}: {e}"))?;
    let size: u64 = parts[6]
        .parse()
        .map_err(|e| format!("size parse error for {fixture}: {e}"))?;
    let major_version: u32 = parts[7]
        .parse()
        .map_err(|e| format!("major_version parse error for {fixture}: {e}"))?;
    let minor_version: u32 = parts[8]
        .parse()
        .map_err(|e| format!("minor_version parse error for {fixture}: {e}"))?;
    let extended_info: Vec<String> = if parts[9].is_empty() {
        Vec::new()
    } else {
        parts[9].split(',').map(|s| s.to_string()).collect()
    };
    let trailer_count: Option<u64> = if parts[10].is_empty() {
        None
    } else {
        Some(
            parts[10]
                .parse()
                .map_err(|e| format!("trailer_count parse error for {fixture}: {e}"))?,
        )
    };
    let trailer_md5_hex: Option<String> = if parts[11].trim_end_matches('\n').is_empty() {
        None
    } else {
        Some(parts[11].trim_end_matches('\n').to_string())
    };

    Ok(EtsSnapshotOracleEntry {
        fixture,
        name,
        kind,
        protection,
        named_table,
        keypos,
        size,
        major_version,
        minor_version,
        extended_info,
        trailer_count,
        trailer_md5_hex,
    })
}
