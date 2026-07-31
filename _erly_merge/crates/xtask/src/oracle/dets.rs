//! DETS fixtures + oracle (erly-dets differential oracle)
//!
//! Two commands, one consumer-facing flow:
//!
//!   gen-dets-fixtures -- runs OTP to produce DETS files covering ordinary
//!                         and grown sets, bags, and both v9 hash methods under
//!                         crates/erly-dets/tests/fixtures/.
//!   gen-dets-oracle   -- runs oracles/dets/probe.erl over those fixtures
//!                         and writes dets_oracle.toml.
//!
//! Each fixture is built from a small deterministic dataset so the oracle
//! regenerates byte-identically on the pinned OTP toolchain. The probe
//! emits per-fixture: type, keypos, no_objects, no_keys, and a sorted list
//! of `term_to_binary(Object)` hex strings. The Rust side encodes its own
//! decoded objects via erly_etf::encode_with_prefix and asserts the sorted
//! hex sequences match.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const DETS_FIXTURE_DIR_REL: &str = "crates/erly-dets/tests/fixtures";
const DETS_PROBE_REL: &str = "oracles/dets/probe.erl";
const DETS_ORACLE_REL: &str = "../erly-dets/tests/fixtures/dets_oracle.toml";
const DETS_FIXTURE_NAMES: &[&str] = &[
    "set-typical.dets",
    "set-grown.dets",
    "set-indexed-phash2.dets",
    "set-indexed-phash.dets",
    "bag-typical.dets",
    "duplicate-bag-typical.dets",
];

/// Erlang escript source that produces one fixture `.dets` file per
/// invocation. `argv[0]` selects the scenario; `argv[1]` is the output path.
const DETS_GEN_ERL: &str = include_str!("../../oracles/dets/gen.erl");

/// Generate the DETS fixture files.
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
        ("set_grown", "set-grown.dets"),
        ("set_indexed_phash2", "set-indexed-phash2.dets"),
        ("set_indexed_phash", "set-indexed-phash.dets"),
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
    /// On-disk position of the free-lists section.
    freelist_pos: u32,
    /// Magic cookie (0x00abcdef for a valid v9 file).
    cookie: u32,
    /// closed_properly flag (1 = closed cleanly, 0 = not).
    closed_properly: u32,
    /// File-format version (always 9).
    version: u32,
    /// Current base modulus for linear hashing.
    m: u32,
    /// Number of allocated hash slots and exclusive traversal bound.
    next: u32,
    /// Configured slot floor.
    min_no_slots: u32,
    /// Configured slot ceiling.
    max_no_slots: u32,
    /// Hash function code (0 = phash, 1 = phash2).
    hash_method: u32,
    /// Linear-hashing split counter.
    n: u32,
    /// 28-entry buddy-system size counters as hex (112 bytes = 224 hex chars).
    buddy_counters: String,
    /// MD5 digest of the digested header span; hex-encoded (16 bytes = 32 hex chars).
    md5: String,
    /// Buddy-system base offset.
    fl_base: u32,
    /// term_to_binary(Object) for each active object, hex-encoded,
    /// sorted lexicographically.
    objects_hex: Vec<String>,
}

/// Regenerate the erly-dets differential oracle.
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

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<DetsOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(p, line)| parse_dets_oracle_line(p, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# dets_oracle.toml -- committed differential oracle for erly-dets\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-dets-fixtures\n\
         #   cargo xtask gen-dets-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/dets/probe.erl\n\
         # Fixtures:    crates/erly-dets/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture         -- fixture filename\n\
         #   table_type      -- \"set\" / \"bag\" / \"duplicate_bag\"\n\
         #   keypos          -- 1-indexed key position within stored tuples\n\
         #   no_objects      -- header no_objects value\n\
         #   no_keys         -- header no_keys value\n\
         #   freelist_pos    -- on-disk offset of the free-lists section\n\
         #   cookie          -- magic cookie (0x00abcdef = 11259375 for valid v9)\n\
         #   closed_properly -- 1 = closed cleanly, 0 = not properly closed\n\
         #   version         -- file-format version (always 9)\n\
         #   m               -- current base modulus for linear hashing\n\
         #   next            -- allocated slot count / exclusive traversal bound\n\
         #   min_no_slots    -- configured slot floor\n\
         #   max_no_slots    -- configured slot ceiling\n\
         #   hash_method     -- hash function code (0 = phash, 1 = phash2)\n\
         #   n               -- linear-hashing split counter\n\
         #   buddy_counters  -- 28 x u32 buddy-system counters, hex-encoded (224 hex chars)\n\
         #   md5             -- header MD5 digest, hex-encoded (32 hex chars; zero = v9(a)/v9(b))\n\
         #   fl_base         -- buddy-system base offset (0 = use default 1336)\n\
         #   objects_hex     -- term_to_binary(Object) per object, hex-encoded,\n\
         #                      sorted lexicographically. Rust encodes its own\n\
         #                      decoded objects via erly_etf::encode_with_prefix\n\
         #                      and asserts the sorted hex sequences match.\n",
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

/// Parse one tab-separated oracle line (19 fields):
///   fixture\ttype\tkeypos\tno_objects\tno_keys\t
///   freelist_pos\tcookie\tclosed_properly\tversion\t
///   m\tnext\tmin_no_slots\tmax_no_slots\thash_method\t
///   n\tbuddy_counters_hex\tmd5_hex\tfl_base\thex1,hex2,...
fn parse_dets_oracle_line(fixture_path: &Path, line: &str) -> Result<DetsOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 19 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=19: {line:?}",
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
    let freelist_pos: u32 = parts[5]
        .parse()
        .map_err(|e| format!("freelist_pos parse error for {fixture}: {e}"))?;
    let cookie: u32 = parts[6]
        .parse()
        .map_err(|e| format!("cookie parse error for {fixture}: {e}"))?;
    let closed_properly: u32 = parts[7]
        .parse()
        .map_err(|e| format!("closed_properly parse error for {fixture}: {e}"))?;
    let version: u32 = parts[8]
        .parse()
        .map_err(|e| format!("version parse error for {fixture}: {e}"))?;
    let m: u32 = parts[9]
        .parse()
        .map_err(|e| format!("m parse error for {fixture}: {e}"))?;
    let next: u32 = parts[10]
        .parse()
        .map_err(|e| format!("next parse error for {fixture}: {e}"))?;
    let min_no_slots: u32 = parts[11]
        .parse()
        .map_err(|e| format!("min_no_slots parse error for {fixture}: {e}"))?;
    let max_no_slots: u32 = parts[12]
        .parse()
        .map_err(|e| format!("max_no_slots parse error for {fixture}: {e}"))?;
    let hash_method: u32 = parts[13]
        .parse()
        .map_err(|e| format!("hash_method parse error for {fixture}: {e}"))?;
    let n: u32 = parts[14]
        .parse()
        .map_err(|e| format!("n parse error for {fixture}: {e}"))?;
    let buddy_counters = parts[15].to_string();
    let md5 = parts[16].to_string();
    let fl_base: u32 = parts[17]
        .parse()
        .map_err(|e| format!("fl_base parse error for {fixture}: {e}"))?;

    let mut objects_hex: Vec<String> = if parts[18].is_empty() {
        vec![]
    } else {
        parts[18].split(',').map(|s| s.trim().to_string()).collect()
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
        freelist_pos,
        cookie,
        closed_properly,
        version,
        m,
        next,
        min_no_slots,
        max_no_slots,
        hash_method,
        n,
        buddy_counters,
        md5,
        fl_base,
        objects_hex,
    })
}
