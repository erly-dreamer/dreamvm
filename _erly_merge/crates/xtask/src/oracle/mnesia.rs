//! Mnesia fixtures + oracle (erly-mnesia differential oracle)

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, write_oracle_file, xtask_dir,
};

// ===========================================================================
// mnesia fixtures + oracle (erly-mnesia differential oracle)
// ===========================================================================
//
// Two commands:
//
//   gen-mnesia-fixtures -- runs `erl -noshell` to produce four mnesia data
//                          directories under
//                          crates/erly-mnesia/tests/fixtures/:
//                            schema-only/ (two tables, no inserts)
//                            disc-copies-typical/ (DCD via ets2dcd + DCL)
//                            disc-only-typical/ (DETS-backed table)
//                            bag-typical/ (bag-typed disc_copies)
//   gen-mnesia-oracle   -- runs oracles/mnesia/probe.erl against each
//                          fixture directory and writes mnesia_oracle.toml.

const MNESIA_FIXTURE_DIR_REL: &str = "crates/erly-mnesia/tests/fixtures";
const MNESIA_PROBE_REL: &str = "oracles/mnesia/probe.erl";
const MNESIA_ORACLE_REL: &str = "../erly-mnesia/tests/fixtures/mnesia_oracle.toml";

const MNESIA_FIXTURE_NAMES: &[&str] = &[
    "schema-only",
    "disc-copies-typical",
    "disc-only-typical",
    "bag-typical",
    "cstruct-fields",
    "ordered-set-numeric-keys",
];

/// Erlang escript that produces one mnesia fixture directory per
/// invocation. `argv[0]` selects the scenario; `argv[1]` is the
/// destination directory (cleared by the caller before this runs).
const MNESIA_GEN_ERL: &str = include_str!("../../oracles/mnesia/gen.erl");

/// Generate all mnesia fixture directories.
pub fn gen_mnesia_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(MNESIA_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_mnesia_fixtures.erl");
    fs::write(&script_path, MNESIA_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("schema_only", "schema-only"),
        ("disc_copies_typical", "disc-copies-typical"),
        ("disc_only_typical", "disc-only-typical"),
        ("bag_typical", "bag-typical"),
        ("cstruct_fields", "cstruct-fields"),
        ("ordered_set_numeric_keys", "ordered-set-numeric-keys"),
    ];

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
        eprintln!("gen-mnesia-fixtures: generating {scenario} -> {dirname} ...");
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
        "gen-mnesia-fixtures: wrote {count} directories to {} (OTP {release})",
        fixtures_dest.display(),
        count = scenarios.len()
    );
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum MnesiaOracleEntry {
    #[serde(rename = "table")]
    Table {
        fixture: String,
        table: String,
        table_type: String,
        storage: String,
        records_hex: Vec<String>,
    },
    #[serde(rename = "cstruct")]
    Cstruct {
        fixture: String,
        table: String,
        access_mode: String,
        load_order: i64,
        majority: bool,
        local_content: bool,
        /// `term_to_binary/1` hex of the snmp ustruct.
        snmp_hex: String,
        /// `term_to_binary/1` hex of user_properties.
        user_properties_hex: String,
        /// `term_to_binary/1` hex of frag_properties.
        frag_properties_hex: String,
        /// `term_to_binary/1` hex of storage_properties.
        storage_properties_hex: String,
    },
    #[serde(rename = "node")]
    Node {
        fixture: String,
        table: String,
        node: String,
        /// OTP storage class for this node: `ram_copies`,
        /// `disc_copies`, `disc_only_copies`, an external alias, or
        /// `unknown` (no replica). Mirrors
        /// `mnesia_lib:storage_type_at_node/2`.
        storage: String,
    },
    #[serde(rename = "dir")]
    Dir {
        fixture: String,
        table_count: u32,
        files: Vec<String>,
    },
}

/// Regenerate the erly-mnesia differential oracle.
pub fn gen_mnesia_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(MNESIA_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(MNESIA_PROBE_REL);
    let output = xtask_dir.join(MNESIA_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = MNESIA_FIXTURE_NAMES
        .iter()
        .map(|name| fixtures_dir.join(name))
        .collect();

    for path in &fixture_paths {
        if !path.exists() {
            return Err(format!(
                "mnesia fixture {} missing; run `cargo xtask gen-mnesia-fixtures` first",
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

    // The probe emits a variable number of lines per directory
    // (one per table plus a directory-summary line). We use the
    // open-ended runner here.
    let stdout = run_probe_open(probe_cmd, &stdin_lines)?;

    let entries: Vec<MnesiaOracleEntry> = parse_mnesia_oracle_lines(&stdout)?;

    let header = format!(
        "# mnesia_oracle.toml -- committed differential oracle for erly-mnesia\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-mnesia-fixtures\n\
         #   cargo xtask gen-mnesia-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/mnesia/probe.erl\n\
         # Fixtures:    crates/erly-mnesia/tests/fixtures/\n\
         #\n\
         # Schema is per-entry-tagged via `kind`:\n\
         #   kind = \"table\"   -- one per (fixture, table); fields:\n\
         #     fixture, table, table_type, storage,\n\
         #     records_hex (term_to_binary per record, hex, sorted lex).\n\
         #   kind = \"cstruct\" -- one per (fixture, user table); the\n\
         #     eight audit-added typed #cstruct{{}} fields:\n\
         #     access_mode, load_order, majority, local_content,\n\
         #     snmp_hex, user_properties_hex, frag_properties_hex,\n\
         #     storage_properties_hex (the four *_hex are\n\
         #     term_to_binary/1 of the stored open-shape term).\n\
         #   kind = \"node\"    -- one per (fixture, user table, node);\n\
         #     OTP's mnesia_lib:storage_type_at_node/2 class per node\n\
         #     appearing in any replica list (drives storage_for_node).\n\
         #   kind = \"dir\"     -- one per fixture; fields:\n\
         #     fixture, table_count, files (sorted basenames).\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-mnesia-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Variant of `run_probe` that does not enforce a 1:1 line ratio.
/// The mnesia probe emits a variable number of lines per directory.
fn run_probe_open(mut cmd: Command, stdin_lines: &[String]) -> Result<Vec<String>, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawning probe: {e}"))?;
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
        .map_err(|e| format!("waiting for probe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("probe exited non-zero: {}", stderr.trim()));
    }
    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("probe output not UTF-8: {e}"))?;
    Ok(stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect())
}

fn parse_mnesia_oracle_lines(lines: &[String]) -> Result<Vec<MnesiaOracleEntry>, String> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            return Err(format!("probe line too short: {line:?}"));
        }
        if let Some(rest) = parts[1].strip_prefix("error:") {
            return Err(format!("probe error for {}: {rest}", parts[0]));
        }
        let fixture = parts[0].to_string();
        match parts[1] {
            "table" if parts.len() >= 6 => {
                let table = parts[2].to_string();
                let table_type = parts[3].to_string();
                let storage = parts[4].to_string();
                let mut records_hex: Vec<String> = if parts[5].is_empty() {
                    Vec::new()
                } else {
                    parts[5].split(',').map(|s| s.trim().to_string()).collect()
                };
                records_hex.sort();
                out.push(MnesiaOracleEntry::Table {
                    fixture,
                    table,
                    table_type,
                    storage,
                    records_hex,
                });
            }
            "cstruct" if parts.len() >= 11 => {
                let table = parts[2].to_string();
                let access_mode = parts[3].to_string();
                let load_order: i64 = parts[4]
                    .parse()
                    .map_err(|e| format!("load_order parse for {fixture}/{table}: {e}"))?;
                let majority: bool = parts[5]
                    .parse()
                    .map_err(|e| format!("majority parse for {fixture}/{table}: {e}"))?;
                let local_content: bool = parts[6]
                    .parse()
                    .map_err(|e| format!("local_content parse for {fixture}/{table}: {e}"))?;
                out.push(MnesiaOracleEntry::Cstruct {
                    fixture,
                    table,
                    access_mode,
                    load_order,
                    majority,
                    local_content,
                    snmp_hex: parts[7].to_string(),
                    user_properties_hex: parts[8].to_string(),
                    frag_properties_hex: parts[9].to_string(),
                    storage_properties_hex: parts[10].to_string(),
                });
            }
            "node" if parts.len() >= 5 => {
                out.push(MnesiaOracleEntry::Node {
                    fixture,
                    table: parts[2].to_string(),
                    node: parts[3].to_string(),
                    storage: parts[4].to_string(),
                });
            }
            "dir" if parts.len() >= 4 => {
                let table_count: u32 = parts[2]
                    .parse()
                    .map_err(|e| format!("table_count parse for {fixture}: {e}"))?;
                let mut files: Vec<String> = if parts[3].is_empty() {
                    Vec::new()
                } else {
                    parts[3].split(',').map(|s| s.trim().to_string()).collect()
                };
                files.sort();
                out.push(MnesiaOracleEntry::Dir {
                    fixture,
                    table_count,
                    files,
                });
            }
            kind => {
                return Err(format!(
                    "unrecognised mnesia probe line kind {kind:?}: {line:?}"
                ));
            }
        }
    }
    Ok(out)
}

// ===========================================================================
