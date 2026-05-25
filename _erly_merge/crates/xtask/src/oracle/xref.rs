//! xref fixtures + oracle (rizer-xref differential oracle)

use std::fs;
use std::process::Command;

use serde::Serialize;

use super::shared::{otp_release, write_oracle_file, xtask_dir};

// ===========================================================================
// xref fixtures + oracle (rizer-xref)
// ===========================================================================
//
// gen-xref-fixtures  -- erlc-compiles three demo modules to .beam files.
// gen-xref-oracle    -- runs OTP xref:m/1 via an escript, emits xref_oracle.toml.

const XREF_FIXTURE_DIR_REL: &str = "crates/rizer-xref/tests/fixtures";
const XREF_ORACLE_REL: &str = "crates/rizer-xref/tests/fixtures/xref_oracle.toml";

/// Erlang escript that compiles the demo modules to .beam files.
///
/// Arguments: DestDir
/// It writes xref_demo_main.beam, xref_demo_util.beam, xref_demo_dep.beam
/// into DestDir.
const XREF_FIXTURE_GEN_ERL: &str = include_str!("../../oracles/xref/fixtures.erl");

/// Erlang escript that loads all three fixture .beam files into one xref
/// session and runs the analysis queries that correspond to what our
/// Rust analyze() function computes. Emits one tab-separated line per module:
///   module\tdeprecated_mfas\tundefined_mfas\tunused_export_mfas\tmodule_call_graph
///
/// Each mfa list is semicolon-separated, each mfa is "M:F/A".
/// The module_call_graph field is a semicolon-separated list of callee module names.
///
/// Note: we add the three analysed modules into xref but do NOT add library
/// modules (lists, erlang, etc.), so stdlib calls appear as undefined in the
/// oracle. The Rust test supplies a LibraryModule for lists which filters those
/// out. The bidirectional equality check in the differential test therefore
/// operates per-module: oracle undefined entries for a module must exactly match
/// what the Rust analyser reports for that module (after the library filter).
const XREF_ORACLE_ERL: &str = include_str!("../../oracles/xref/oracle.erl");

/// Compile the three xref demo modules to .beam files.
pub fn gen_xref_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or("could not determine workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(XREF_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dir)
        .map_err(|e| format!("creating {}: {e}", fixtures_dir.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_xref_fixtures.erl");
    fs::write(&script_path, XREF_FIXTURE_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let fixtures_str = fixtures_dir
        .to_str()
        .ok_or("non-UTF-8 fixtures path")?
        .to_string();

    eprintln!(
        "gen-xref-fixtures: compiling demo modules to {} ...",
        fixtures_dir.display()
    );

    let status = Command::new("escript")
        .arg(&script_path)
        .arg(&fixtures_str)
        .current_dir(tmpdir.path())
        .status()
        .map_err(|e| format!("spawning escript: {e}"))?;

    if !status.success() {
        return Err(format!(
            "escript exited non-zero (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    let beams = [
        "xref_demo_main.beam",
        "xref_demo_util.beam",
        "xref_demo_dep.beam",
    ];
    for b in &beams {
        let path = fixtures_dir.join(b);
        if !path.exists() {
            return Err(format!("expected fixture not produced: {}", path.display()));
        }
        eprintln!("  wrote {}", path.display());
    }

    eprintln!("gen-xref-fixtures: done (OTP {release})");
    Ok(())
}

/// Regenerate the rizer-xref differential oracle.
///
/// Runs OTP `xref:m/1` via an escript against each fixture .beam and
/// writes `xref_oracle.toml`.
///
/// Oracle TOML schema:
///   [[entry]]
///   module        -- module name (string)
///   deprecated    -- [["M", "F", A], ...]  (xmfa triples)
///   undefined     -- [["M", "F", A], ...]
///   unused_exports -- [["M", "F", A], ...]
pub fn gen_xref_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or("could not determine workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(XREF_FIXTURE_DIR_REL);
    let oracle_path = workspace_root.join(XREF_ORACLE_REL);

    let modules = ["xref_demo_main", "xref_demo_util", "xref_demo_dep"];

    for m in &modules {
        let beam = fixtures_dir.join(format!("{m}.beam"));
        if !beam.exists() {
            return Err(format!(
                "fixture {} missing; run `cargo xtask gen-xref-fixtures` first",
                beam.display()
            ));
        }
    }

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    let script_path = tmpdir.path().join("gen_xref_oracle.erl");
    fs::write(&script_path, XREF_ORACLE_ERL)
        .map_err(|e| format!("writing oracle gen script: {e}"))?;

    let fixtures_str = fixtures_dir
        .to_str()
        .ok_or("non-UTF-8 fixtures path")?
        .to_string();

    let out = Command::new("escript")
        .arg(&script_path)
        .arg(&fixtures_str)
        .current_dir(tmpdir.path())
        .output()
        .map_err(|e| format!("spawning escript: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("oracle escript exited non-zero: {}", stderr.trim()));
    }

    let stdout =
        String::from_utf8(out.stdout).map_err(|e| format!("oracle output not UTF-8: {e}"))?;

    let mut entries: Vec<XrefOracleEntry> = Vec::new();

    for line in stdout.lines().filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 5 {
            return Err(format!(
                "oracle output line has {} fields, expected 5: {line:?}",
                parts.len()
            ));
        }
        let module = parts[0].to_string();
        let deprecated = parse_mfa_list(parts[1])?;
        let undefined = parse_mfa_list(parts[2])?;
        let unused_exports = parse_mfa_list(parts[3])?;
        let module_call_graph = parse_mod_list(&module, parts[4]);
        entries.push(XrefOracleEntry {
            module,
            deprecated,
            undefined,
            unused_exports,
            module_call_graph,
        });
    }

    if entries.len() != modules.len() {
        return Err(format!(
            "expected {} oracle entries, got {} -- stdout: {}",
            modules.len(),
            entries.len(),
            stdout.trim()
        ));
    }

    let header = format!(
        "# xref_oracle.toml -- committed differential oracle for rizer-xref\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-xref-fixtures\n\
         #   cargo xtask gen-xref-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Fixtures:    crates/rizer-xref/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   module             -- module name\n\
         #   deprecated         -- [[M, F, A], ...] xmfa triples deprecated and called\n\
         #   undefined          -- [[M, F, A], ...] xmfa triples that are undefined\n\
         #   unused_exports     -- [[M, F, A], ...] exports not used by any analysed module\n\
         #   module_call_graph  -- [[from, to], ...] module-level call edges from this module\n",
    );

    let count = entries.len();
    let body = toml::to_string(&XrefOracleFile { entry: entries })
        .map_err(|e| format!("serialising oracle TOML: {e}"))?;
    write_oracle_file(&oracle_path, &header, &body)?;

    eprintln!(
        "gen-xref-oracle: wrote {count} oracle entries to {} (OTP {release})",
        oracle_path.display()
    );
    Ok(())
}

#[derive(Serialize)]
struct XrefOracleFile {
    entry: Vec<XrefOracleEntry>,
}

#[derive(Serialize)]
struct XrefOracleEntry {
    /// Module name.
    module: String,
    /// [M, F, A] triples that are deprecated and called.
    deprecated: Vec<Vec<String>>,
    /// [M, F, A] triples that are undefined (not in analysed set, library, or BIFs).
    undefined: Vec<Vec<String>>,
    /// [M, F, A] triples that are exported but not imported by any analysed module.
    unused_exports: Vec<Vec<String>>,
    /// [from, to] module-level call edges where `from` is this module.
    module_call_graph: Vec<Vec<String>>,
}

/// Parse a semicolon-separated list of module names into [[from, to]] pairs.
///
/// `from` is the caller module (the current oracle entry's module name).
/// Each entry in `s` is just the callee module name atom (e.g. "lists").
/// Returns `[[from, callee], ...]` sorted by callee name.
/// Empty string returns empty vec.
fn parse_mod_list(from: &str, s: &str) -> Vec<Vec<String>> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut pairs: Vec<Vec<String>> = s
        .split(';')
        .map(|to| vec![from.to_string(), to.to_string()])
        .collect();
    pairs.sort();
    pairs
}

/// Parse a semicolon-separated list of "M:F/A" strings into [[M, F, A]] triples.
/// Empty string returns empty vec.
fn parse_mfa_list(s: &str) -> Result<Vec<Vec<String>>, String> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(';')
        .map(|mfa| {
            // Format: "M:F/A"
            let colon = mfa
                .rfind(':')
                .ok_or_else(|| format!("no ':' in mfa {mfa:?}"))?;
            let slash = mfa
                .rfind('/')
                .ok_or_else(|| format!("no '/' in mfa {mfa:?}"))?;
            if slash <= colon {
                return Err(format!("bad mfa format {mfa:?}"));
            }
            let m = mfa[..colon].to_string();
            let f = mfa[colon + 1..slash].to_string();
            let a = mfa[slash + 1..].to_string();
            Ok(vec![m, f, a])
        })
        .collect()
}
