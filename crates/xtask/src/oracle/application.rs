//! `gen-application-oracle` subcommand: PARTIAL regenerator for the committed
//! `application` oracle via the shared `otp_expr` harness, with an honest
//! curated carve-out for the state-dependent bulk of the surface.
//!
//! # Why a PARTIAL regenerator (and not a full one)
//!
//! `application:` is stateful and depends on what a node has loaded/started.
//! Most observable answers are NOT reproducible from a per-entry headless OTP
//! expression:
//!
//!   - **which_applications/0 / loaded_applications/0**: snapshot the node's
//!     running / loaded application set. That set differs between a fresh OTP
//!     node and a DREAM boot and drifts over time -- no expression yields a
//!     reproducible value. Curated (shape only).
//!   - **get_key(kernel, vsn)**: returns kernel's version string, which bumps
//!     with every OTP release. Authoring the literal would rot on the next pin.
//!     Curated (shape only).
//!   - **start/1 / ensure_all_started/1 on a missing app**: fail with a load
//!     error embedding the platform's `strerror(ENOENT)` text ("no such file or
//!     directory"), which is not portable. Curated (shape only).
//!
//! These 5 entries are read through verbatim as `curated = true` with a concrete
//! `curated_reason` (manually verified against the OTP source cited per entry).
//!
//! # The driveable subset (`otp_expr`)
//!
//! Ten calls DO project a deterministic, environment-INDEPENDENT scalar: the
//! "app-not-loaded / not-started" paths and self-contained `set_env` round-trips
//! whose value the expression itself supplies. Given a running application
//! controller (which owns `ac_tab`), the *result value* of each is fixed by the
//! call arguments alone, not by node state. Both OTP and DREAM (via the real
//! `application_controller.beam` gen_server -- ADR 0012) answer identically:
//!
//!   - `get_env/2` absent       -> `undefined` (the `make_ref()` sentinel path).
//!   - `get_env/3` absent       -> the caller's Default, echoed verbatim.
//!   - `set_env/3` + `get_env/2` -> `{ok, Val}` (value supplied by the expr).
//!   - `get_env/3` present      -> the stored value (Default ignored).
//!   - `get_all_env/1` after set -> `[{Key, Val}]`.
//!   - `get_key/2` absent       -> `undefined`.
//!   - `get_all_key/1` absent   -> `undefined`.
//!   - `get_all_env/1` absent   -> `[]`.
//!   - `stop/1` not-started     -> `{error, {not_started, App}}`.
//!   - `get_application/1` of an unowned process -> `undefined`.
//!
//! Each carries an `otp_expr`; the generator drives it through `erl -noshell`
//! (wrapped in `begin ... end` so a multi-statement set_env round-trip works)
//! and authors `expected_value` from OTP's actual output via
//! `dream_oracle_fmt:fmt/1`. The consuming test boots the real OTP AC and runs
//! the BEAM-observable equivalent through DREAM's interpreter (no mocks).
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every non-curated `expected_value`.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons, `[provenance]`, and every curated entry in full -- so a
//!   no-op regeneration is byte-stable.

use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed application oracle path, relative to the workspace root.
///
/// The `dreamvm-application` crate was retired (ADR 0012): the OTP application
/// controller is the canonical path, exercised by the AC-boot integration tests
/// in the top-level `dreamvm` crate, which owns this oracle.
const APPLICATION_ORACLE_REL: &str = "crates/dreamvm/tests/oracles/application_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct ApplicationEntry {
    name: String,
    /// The canonical OTP expression projecting a deterministic, environment-
    /// stable scalar. `None` for curated entries (no `otp_expr` field).
    otp_expr: Option<String>,
}

impl ApplicationEntry {
    /// True if this entry has no `otp_expr` (curated; read through verbatim).
    fn curated(&self) -> bool {
        self.otp_expr.is_none()
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct ApplicationFile {
    entries: Vec<ApplicationEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<ApplicationFile, String> {
    let value: toml::Value = toml::from_str(committed)
        .map_err(|e| format!("parsing committed application oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed application oracle has no [[entries]] array")?;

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
        entries.push(ApplicationEntry { name, otp_expr });
    }
    Ok(ApplicationFile { entries })
}

/// Regenerate the deterministic subset of the application oracle TOML from the
/// pinned OTP and write it.  Curated entries are read through.
pub fn gen_application_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_application_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(APPLICATION_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-application-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed application oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file.  Returns an error (describing the
/// drift) if they differ, but never writes.  This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub(crate) fn verify_application_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_application_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(APPLICATION_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-application-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "application oracle drift: regenerating from OTP {otp_version} produces a file that \
             differs from the committed {}. Run `cargo xtask gen-application-oracle` to refresh \
             it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory.  Returns `(toml, otp_version, entry_count)`.  Spawns `erl` once
/// but writes nothing -- both the write and verify paths build on this.
fn build_application_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(APPLICATION_ORACLE_REL);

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
///
/// Each `otp_expr` is wrapped in `begin ... end` so a multi-statement entry
/// (e.g. a `set_env` write followed by a `get_env` read) evaluates to its last
/// expression -- the value `dream_oracle_fmt:fmt/1` renders. A live application
/// controller is implicit: `erl` boots kernel, whose AC owns `ac_tab`, so the
/// env reads/writes resolve exactly as a booted DREAM node's AC would.
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &ApplicationFile,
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
            "io:format(\"{idx}|~s~n\", [dream_oracle_fmt:fmt(begin {expr} end)]), ",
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
        .map_err(|e| format!("spawning erl -noshell for application oracle generation: {e}"))?;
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
    parsed: &ApplicationFile,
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
