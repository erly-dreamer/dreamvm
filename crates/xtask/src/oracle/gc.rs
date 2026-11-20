//! `gen-gc-oracle` subcommand: fully regenerate the gc_stress oracle by
//! driving the pinned OTP over each entry's `otp_expr`.
//!
//! The gc_stress oracle (`crates/dreamvm-core-exec/tests/oracles/gc_stress_oracle.toml`)
//! carries 4 entries: `gc_stress:run(N, 0)` for N in {0, 1, 10, 500}. These
//! are pure integer-arithmetic results determined by the recurrence:
//!
//! ```
//! run(0, A) -> A;
//! run(N, A) when N > 0 -> run(N - 1, A + N * 3 + 3).
//! ```
//!
//! Each entry's `otp_expr` inlines this recurrence and drives it via
//! `erl -noshell`. The generator authors every `expected_value` from OTP's
//! actual output via `dream_oracle_fmt:fmt/1`. A no-op regeneration is
//! byte-stable: the same OTP version always produces the same integers.

use super::{
    compile_term_formatter, mise_in_workspace, read_oracle_preamble, render_expected_values,
    verify_oracle_output, write_oracle_output,
};

/// The committed gc_stress oracle path, relative to the workspace root.
const GC_STRESS_ORACLE_REL: &str = "crates/dreamvm-core-exec/tests/oracles/gc_stress_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct GcStressEntry {
    name: String,
    /// The `oracle_tag` routing key; `curated` marks the non-regeneratable
    /// carve-out (none in gc_stress_oracle.toml currently, but handled for
    /// robustness).
    oracle_tag: Option<String>,
    /// The canonical OTP expression: inlines the gc_stress recurrence and
    /// evaluates to the accumulator result. `None` for curated entries.
    otp_expr: Option<String>,
}

impl GcStressEntry {
    /// True if this entry is the curated carve-out.
    fn curated(&self) -> bool {
        self.oracle_tag.as_deref() == Some("curated")
    }
}

/// The whole committed gc_stress oracle, used only to enumerate entries.
struct GcStressFile {
    entries: Vec<GcStressEntry>,
}

/// Parse the committed gc_stress oracle's `[[entries]]` into the fields the
/// generator needs. A malformed entry is a hard error.
fn parse_entries(committed: &str) -> Result<GcStressFile, String> {
    let value: toml::Value = toml::from_str(committed)
        .map_err(|e| format!("parsing committed gc_stress oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed gc_stress oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("gc_stress oracle entry missing string field \"name\"")?;
        let oracle_tag = raw
            .get("oracle_tag")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let otp_expr = raw
            .get("otp_expr")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(GcStressEntry {
            name,
            oracle_tag,
            otp_expr,
        });
    }
    Ok(GcStressFile { entries })
}

/// Regenerate the gc_stress oracle from the pinned OTP.
pub fn gen_gc_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_gc_stress_oracle_toml()?;
    write_oracle_output(
        "gen-gc-oracle",
        GC_STRESS_ORACLE_REL,
        &toml,
        &otp_version,
        &format!("{n} entries"),
    )
}

/// Verify the committed gc_stress oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_gc_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_gc_stress_oracle_toml()?;
    verify_oracle_output(
        "gen-gc-oracle",
        "gc_stress",
        GC_STRESS_ORACLE_REL,
        &regenerated,
        &otp_version,
    )
}

/// Drive the pinned OTP over every non-curated gc_stress entry and render the
/// oracle TOML in memory. Returns `(toml, otp_version, entry_count)`. Spawns
/// `erl` once but writes nothing.
fn build_gc_stress_oracle_toml() -> Result<(String, String, usize), String> {
    let (workspace_root, otp_version, committed) = read_oracle_preamble(GC_STRESS_ORACLE_REL)?;
    let parsed = parse_entries(&committed)?;

    // Compile the canonical numeric term formatter (see compile_term_formatter).
    let fmt_dir = compile_term_formatter(&workspace_root)?;

    let captured = drive_entries(&workspace_root, fmt_dir.path(), &parsed)?;

    let toml = render_expected_values(
        &committed,
        &parsed.entries,
        |e| e.name.as_str(),
        GcStressEntry::curated,
        &captured,
    )?;
    Ok((toml, otp_version, parsed.entries.len()))
}

/// Drive every non-curated gc_stress entry's `otp_expr` through a single
/// `erl -noshell` program and record OTP's output keyed by entry position.
fn drive_entries(
    workspace_root: &std::path::Path,
    fmt_dir: &std::path::Path,
    parsed: &GcStressFile,
) -> Result<std::collections::HashMap<usize, String>, String> {
    let mut prog = String::new();
    for (idx, e) in parsed.entries.iter().enumerate() {
        if e.curated() {
            continue;
        }
        let expr = e.otp_expr.as_deref().ok_or_else(|| {
            format!(
                "gc_stress entry {:?}: non-curated entry has no otp_expr -- the harness \
                 needs a canonical OTP expression for every driveable tag (ADR 0008)",
                e.name
            )
        })?;
        prog.push_str(&format!(
            "io:format(\"{idx}|~s~n\", [dream_oracle_fmt:fmt({expr})]), ",
            idx = idx,
            expr = expr,
        ));
    }
    prog.push_str("halt(0).");

    let out = mise_in_workspace(workspace_root)
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-pa",
            &fmt_dir.display().to_string(),
            "-eval",
            &prog,
        ])
        .output()
        .map_err(|e| format!("spawning erl -noshell for gc_stress oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut captured: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (idx_str, term) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("transcript line {line:?} has a non-numeric index"))?;
        captured.insert(idx, term.to_string());
    }
    Ok(captured)
}
