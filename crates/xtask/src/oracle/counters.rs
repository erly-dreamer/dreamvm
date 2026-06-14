//! `gen-counters-oracle` subcommand: regenerate the deterministic subset of the
//! committed `counters:*` BIF oracle by driving the pinned OTP over each entry's
//! `otp_expr`, and read the curated subset through verbatim.
//!
//! # The `otp_expr` harness
//!
//! A `counters` ref is opaque, so every entry is fully isolated: a single
//! Erlang expression `(fun() -> ... end)()` constructs a fresh counter array via
//! `counters:new/2`, mutates it (add/sub/put), and projects a deterministic
//! scalar -- a cell value via `get/2`, or a field of `info/1` (`size` /
//! `maps:size`). These entries carry an `otp_expr`; the generator drives each
//! through `erl -noshell` and authors `expected_value` from OTP's actual output
//! via `dream_oracle_fmt:fmt/1`.
//!
//! # The curated carve-outs (no `otp_expr`)
//!
//! - **`info/1` memory** (`info_atomics_memory`, `info_wc_memory`): the `memory`
//!   field is a representation-dependent byte count (atomics array allocation
//!   overhead differs build-to-build); not a reproducible scalar. The consuming
//!   test asserts only that `memory` is a non-negative integer, matching OTP
//!   returning an integer.
//!
//! - **Exception entries** (`expected_exception`): out-of-range index and
//!   non-counter ref raise `badarg`; the `otp_expr` harness is value-only.
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every non-curated `expected_value`, rendered via
//!   `dream_oracle_fmt:fmt/1`.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons (`name` / `function` / `arity` / `args` / `oracle_tag`
//!   / `otp_expr` / `curated` / `curated_reason`), `[provenance].generated_at`,
//!   and every curated entry in full.

use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed counters oracle path, relative to the workspace root.
const COUNTERS_ORACLE_REL: &str = "crates/dreamvm-bif-erlang/tests/oracles/counters_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct CountersEntry {
    name: String,
    /// The canonical OTP expression: constructs a fresh counter ref, mutates
    /// it, and projects a deterministic scalar. `None` for curated entries
    /// (no `otp_expr` field in the TOML).
    otp_expr: Option<String>,
}

impl CountersEntry {
    /// True if this entry has no `otp_expr` (curated; read through verbatim).
    fn curated(&self) -> bool {
        self.otp_expr.is_none()
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct CountersFile {
    entries: Vec<CountersEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<CountersFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed counters oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed counters oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("entry missing string field \"name\"")?;
        let otp_expr = raw
            .get("otp_expr")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(CountersEntry { name, otp_expr });
    }
    Ok(CountersFile { entries })
}

/// Regenerate the deterministic subset of the counters oracle TOML from the
/// pinned OTP and write it.  Curated entries are read through.
pub fn gen_counters_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_counters_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(COUNTERS_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-counters-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed counters oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file.  Returns an error (describing the
/// drift) if they differ, but never writes.  This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub(crate) fn verify_counters_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_counters_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(COUNTERS_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-counters-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "counters oracle drift: regenerating from OTP {otp_version} produces a file that \
             differs from the committed {}. Run `cargo xtask gen-counters-oracle` to refresh \
             it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory.  Returns `(toml, otp_version, entry_count)`.  Spawns `erl` once
/// but writes nothing -- both the write and verify paths build on this.
fn build_counters_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(COUNTERS_ORACLE_REL);

    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let parsed = parse_entries(&committed)?;

    // Compile the canonical numeric term formatter (see compile_term_formatter).
    let fmt_dir = compile_term_formatter()?;

    let captured = drive_entries(fmt_dir.path(), &parsed)?;

    let toml = render_toml(&committed, &parsed, &captured)?;
    Ok((toml, otp_version, parsed.entries.len()))
}

/// Drive every non-curated entry's `otp_expr` through a single `erl -noshell`
/// program and record OTP's output keyed by the entry's *position* in the full
/// entry list.  Positional (not name) keying is robust to any future duplicate
/// `name` value and keeps the renderer's walk in lock-step with the captured map.
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &CountersFile,
) -> Result<std::collections::HashMap<usize, String>, String> {
    let mut prog = String::new();
    for (idx, e) in parsed.entries.iter().enumerate() {
        if e.curated() {
            continue;
        }
        let expr = e.otp_expr.as_deref().ok_or_else(|| {
            format!(
                "entry {:?}: non-curated entry has no otp_expr (the harness requires a \
                 canonical OTP expression for every driveable entry; ADR 0008)",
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

    let out = Command::new("mise")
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
        .map_err(|e| format!("spawning erl -noshell for counters oracle generation: {e}"))?;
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

/// Re-emit the committed file, substituting each driveable entry's
/// `expected_value` with OTP's authored output.  The header, comment blocks,
/// entry skeletons, and curated entries are read through verbatim, so a no-op
/// regeneration is byte-stable except for value lines authored from OTP.
///
/// Entries are matched to their OTP capture by *position* (not name).
fn render_toml(
    committed: &str,
    parsed: &CountersFile,
    captured: &std::collections::HashMap<usize, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    // The index of the entry whose block we are currently inside.
    // `None` until the first `name = ` line.  Each `name = ` advances.
    let mut cur_idx: Option<usize> = None;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if trimmed.starts_with("name = \"") {
            cur_idx = Some(cur_idx.map_or(0, |i| i + 1));
        }

        if let Some(idx) = cur_idx
            && let Some(entry) = parsed.entries.get(idx)
            && !entry.curated()
            && trimmed.starts_with("expected_value = ")
        {
            let name = &entry.name;
            let value = captured
                .get(&idx)
                .ok_or_else(|| format!("entry {name:?}: no OTP capture for expected_value"))?;
            out.push_str(&format!("expected_value = \"{}\"\n", toml_escape(value)));
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    Ok(out)
}

/// Escape a captured term for embedding in a double-quoted TOML basic string.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
