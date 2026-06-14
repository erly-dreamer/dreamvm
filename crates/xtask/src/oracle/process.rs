//! `gen-process-oracle` subcommand: regenerate the deterministic subset of the
//! committed process oracle by driving the pinned OTP over each entry's
//! `otp_expr`, and read the non-deterministic subset through verbatim.
//!
//! # The `oracle_tag` -> `otp_expr` harness (shared with `gen-maps-oracle`)
//!
//! Process lifecycle behaviour (spawn / link / monitor / trap_exit / demonitor-
//! flush) is internal signal-queue state the consuming test asserts on directly
//! (a `ProcessStatus` variant, a mailbox length, a queued-`Signal::Down` count).
//! The TOML cannot serialise that state, and the test compares a *projection* of
//! the result, not a raw term. So each driveable entry carries an `otp_expr`: a
//! complete Erlang expression that spins up an ISOLATED subject process, runs the
//! exact lifecycle, and projects the BEAM-observable equivalent the test compares
//! -- a mailbox message count (`process_info(self(), message_queue_len)`), a DOWN-
//! message count, or an aliveness boolean (`is_process_alive/1`).
//!
//! The generator drives every `otp_expr` through a single `erl -noshell` program
//! and authors that entry's `expected_value` from OTP's actual output, rendered
//! via the shared `dream_oracle_fmt:fmt/1`. No human authors a driveable value;
//! a no-op regeneration replaces any hand edit with OTP's output. This satisfies
//! the ADR 0008 amendment ("Generator must regenerate; a narrow `curated`
//! carve-out is the only exception").
//!
//! # The `curated` carve-out (ADR 0008 amendment)
//!
//! Two `status` entries carry `oracle_tag = "curated"` and no `otp_expr`. Their
//! DREAM-side projection is the `ProcessStatus::Exiting` variant plus, for the
//! kill case, the "no EXIT message delivered" invariant. The only BEAM-observable
//! projection (`is_process_alive/1` -> a boolean) flattens both lethal paths
//! (link-propagated abnormal exit vs direct `exit/2` kill) to the same `false`
//! and cannot capture "kill delivered no message", so authoring them from OTP
//! would WEAKEN the assertion. They are the canonical `curated` case here --
//! manually verified against the `erl_proc_sig_queue.c` citations in the TOML,
//! read through verbatim by the generator. Same shape as the maps `ho_skip` and
//! bif process-BIF carve-outs.
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every non-curated `expected_value` string, rendered
//!   via `dream_oracle_fmt:fmt/1`.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons (`name` / `description` / `expected_kind` / `oracle_tag`
//!   / `otp_expr`), `[provenance].generated_at`, and every curated entry in full.

use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed process oracle path, relative to the workspace root.
const PROCESS_ORACLE_REL: &str = "crates/dreamvm-process/tests/oracles/process_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct ProcessEntry {
    name: String,
    /// The `oracle_tag` routing key; `curated` marks the non-deterministic
    /// carve-out (a `ProcessStatus` projection no BEAM one-liner can capture).
    oracle_tag: Option<String>,
    /// The canonical OTP expression: spins up the subject, runs the lifecycle,
    /// and projects the comparable scalar. `None` for curated entries.
    otp_expr: Option<String>,
}

impl ProcessEntry {
    /// True if this entry is the curated carve-out (a status entry, no `otp_expr`).
    fn curated(&self) -> bool {
        self.oracle_tag.as_deref() == Some("curated")
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct ProcessFile {
    entries: Vec<ProcessEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<ProcessFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed process oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed process oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("entry missing string field \"name\"")?;
        let oracle_tag = raw
            .get("oracle_tag")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let otp_expr = raw
            .get("otp_expr")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(ProcessEntry {
            name,
            oracle_tag,
            otp_expr,
        });
    }
    Ok(ProcessFile { entries })
}

/// Regenerate the deterministic subset of the process oracle TOML from the
/// pinned OTP and write it. The curated `status` entries are read through.
pub fn gen_process_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_process_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(PROCESS_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-process-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed process oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_process_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_process_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(PROCESS_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-process-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "process oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-process-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` once but
/// writes nothing -- both the write and verify paths build on this.
fn build_process_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(PROCESS_ORACLE_REL);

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
/// entry list.
///
/// Positional (not name) keying matches the maps/lists/bif regenerators: it is
/// robust to any future duplicate `name` value and keeps the renderer's walk in
/// lock-step with the captured map.
///
/// Every process `otp_expr` is a value expression (no driveable entry models an
/// exception), so the program prints `"IDX|<term>"` per entry; an `otp_expr`
/// that unexpectedly raised would crash the whole `erl` run and surface as a
/// non-zero exit, flagged loud (ADR 0008).
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &ProcessFile,
) -> Result<std::collections::HashMap<usize, String>, String> {
    let mut prog = String::new();
    for (idx, e) in parsed.entries.iter().enumerate() {
        if e.curated() {
            continue;
        }
        let expr = e.otp_expr.as_deref().ok_or_else(|| {
            format!(
                "entry {:?}: non-curated entry has no otp_expr -- the harness needs a \
                 canonical OTP expression for every driveable tag (ADR 0008)",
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
        .map_err(|e| format!("spawning erl -noshell for process oracle generation: {e}"))?;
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
/// `expected_value` with OTP's authored output. The header, comment blocks,
/// entry skeletons (`oracle_tag`, `otp_expr`, `expected_kind`), and curated
/// entries are read through verbatim, so a no-op regeneration is byte-stable
/// except for value lines authored from OTP.
///
/// Entries are matched to their OTP capture by *position* (not name): the
/// renderer counts `[[entries]]` blocks (one per `name = ` line) and uses that
/// index into `parsed.entries`.
fn render_toml(
    committed: &str,
    parsed: &ProcessFile,
    captured: &std::collections::HashMap<usize, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    // The index of the entry whose block we are currently inside. `None` until
    // the first `name = ` line. Each `name = ` advances to the next entry.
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
