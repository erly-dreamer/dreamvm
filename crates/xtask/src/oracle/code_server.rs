//! `gen-code-server-oracle` subcommand: PARTIAL regenerator for the committed
//! `dreamvm-core-code` code-server oracle via the shared `otp_expr` harness, with an
//! honest curated carve-out for the bulk of the file.
//!
//! # Why a PARTIAL regenerator (and not a full one)
//!
//! `code_server` is the canonical case the ADR 0008 amendment carves out: most
//! of its committed entries assert DREAM-internal mechanisms whose "OTP value"
//! is a *semantic concept*, not a scalar projectable from a headless `code:`
//! call. There is nothing for the `otp_expr` harness to drive:
//!
//!   - **Two-version model** (`load_fresh` / `load_upgrade` / `load_not_purged`):
//!     `loaded` / `upgraded` / `not_purged` are DREAM `LoadResult` variants that
//!     name OTP's *private* `code_server.erl::load_code/4` state machine. No
//!     `code:` BIF returns these atoms from a headless expression.
//!   - **Boot-script parser** (10 `boot_*` + `on_load_*`): assert the structural
//!     shape DREAM's `parse_boot_script` ETF parser yields. OTP's equivalent is
//!     `init.erl`'s private `eval_script/2`, not callable headless, and the
//!     assertions are shape checks (variant + arity), not scalar projections.
//!   - **Purge** (`soft_purge_*` / `hard_purge_*`): exercise DREAM's internal
//!     registry `remove_old`; no headless `code:` projection mirrors them.
//!
//! These 14 entries are read through verbatim as `curated = true` with a concrete
//! `curated_reason` (manually verified against the OTP source cited per entry).
//!
//! # The driveable subset (`otp_expr`)
//!
//! Three `code:` BIFs DO project a deterministic scalar that is stable across
//! OTP's install and DREAM's environment -- by projecting the *classification*,
//! never an absolute path:
//!
//!   - `code:which(<absent>)`     -> `non_existing` (a deterministic atom).
//!   - `code:is_loaded(<absent>)` -> `false`.
//!   - `code:is_loaded(<loaded>)` -> projected to `file_tuple` (the `{file, _}`
//!     SHAPE, dropping the absolute path OTP and DREAM would never agree on).
//!
//! Each carries an `otp_expr`; the generator drives it through `erl -noshell`
//! and authors `expected_value` from OTP's actual output via
//! `dream_oracle_fmt:fmt/1`. The consuming test runs the BEAM-observable
//! equivalent against the *real* DREAM `CodePath` / `CodeServer` (no mocks).
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every non-curated `expected_value`.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons, `[provenance]`, and every curated entry in full -- so a
//!   no-op regeneration is byte-stable.

use super::{
    compile_term_formatter, mise_in_workspace, read_oracle_preamble, render_expected_values,
    verify_oracle_output, write_oracle_output,
};

/// The committed code_server oracle path, relative to the workspace root.
const CODE_SERVER_ORACLE_REL: &str =
    "crates/dreamvm-core-code/tests/oracles/code_server_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct CodeServerEntry {
    name: String,
    /// The canonical OTP expression projecting a deterministic, environment-
    /// stable scalar. `None` for curated entries (no `otp_expr` field).
    otp_expr: Option<String>,
}

impl CodeServerEntry {
    /// True if this entry has no `otp_expr` (curated; read through verbatim).
    fn curated(&self) -> bool {
        self.otp_expr.is_none()
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct CodeServerFile {
    entries: Vec<CodeServerEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<CodeServerFile, String> {
    let value: toml::Value = toml::from_str(committed)
        .map_err(|e| format!("parsing committed code_server oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed code_server oracle has no [[entries]] array")?;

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
        entries.push(CodeServerEntry { name, otp_expr });
    }
    Ok(CodeServerFile { entries })
}

/// Regenerate the deterministic subset of the code_server oracle TOML from the
/// pinned OTP and write it.  Curated entries are read through.
pub fn gen_code_server_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_code_server_oracle_toml()?;
    write_oracle_output(
        "gen-code-server-oracle",
        CODE_SERVER_ORACLE_REL,
        &toml,
        &otp_version,
        &format!("{n} entries"),
    )
}

/// Verify the committed code_server oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file.  Returns an error (describing the
/// drift) if they differ, but never writes.  This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub(crate) fn verify_code_server_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_code_server_oracle_toml()?;
    verify_oracle_output(
        "gen-code-server-oracle",
        "code_server",
        CODE_SERVER_ORACLE_REL,
        &regenerated,
        &otp_version,
    )
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory.  Returns `(toml, otp_version, entry_count)`.  Spawns `erl` once
/// but writes nothing -- both the write and verify paths build on this.
fn build_code_server_oracle_toml() -> Result<(String, String, usize), String> {
    let (workspace_root, otp_version, committed) = read_oracle_preamble(CODE_SERVER_ORACLE_REL)?;
    let parsed = parse_entries(&committed)?;

    // Compile the canonical numeric term formatter (see compile_term_formatter).
    let fmt_dir = compile_term_formatter(&workspace_root)?;

    let captured = drive_entries(&workspace_root, fmt_dir.path(), &parsed)?;

    let toml = render_expected_values(
        &committed,
        &parsed.entries,
        |e| e.name.as_str(),
        CodeServerEntry::curated,
        &captured,
    )?;
    Ok((toml, otp_version, parsed.entries.len()))
}

/// Drive every non-curated entry's `otp_expr` through a single `erl -noshell`
/// program and record OTP's output keyed by the entry's *position* in the full
/// entry list.  Positional (not name) keying is robust to any future duplicate
/// `name` value and keeps the renderer's walk in lock-step with the captured map.
fn drive_entries(
    workspace_root: &std::path::Path,
    fmt_dir: &std::path::Path,
    parsed: &CodeServerFile,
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
        .map_err(|e| format!("spawning erl -noshell for code_server oracle generation: {e}"))?;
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
