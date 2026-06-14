//! `gen-maps-oracle` subcommand: fully regenerate the committed maps oracle by
//! driving the pinned OTP toolchain over each entry's `otp_expr`.
//!
//! # What it does
//!
//! Like `gen-bif-oracle` / `gen-lists-oracle` (and unlike the legacy spot-check
//! probe this replaced), this command drives the pinned OTP over the *entire
//! committed input set* and authors every reproducible entry's value from OTP's
//! actual output -- the generator, not a human, owns each value. That satisfies
//! the ADR 0008 amendment ("Generator must regenerate; a narrow `curated`
//! carve-out is the only exception").
//!
//! # The `oracle_tag` -> `otp_expr` harness
//!
//! Maps BIFs take `Term::Map` arguments, which the term-notation oracle format
//! cannot express (no map literal syntax) and which the consuming test never
//! compares directly -- it compares a *projection* of the result (a size, a
//! looked-up value, a tuple element, a list length, a cons/keylist shape
//! sentinel). The projection logic lives in the DREAM-side test (keyed by
//! `oracle_tag`, since the test must construct the maps in Rust) and is mirrored
//! on the OTP side by the entry's `otp_expr`: a complete Erlang expression that
//! constructs the canonical input, calls `maps:F(...)`, and applies the same
//! projection, evaluating to the comparable scalar / atom / tuple the DREAM test
//! produces.
//!
//! `otp_expr` is the single canonical input source: the generator drives it
//! through OTP to author `expected_value` (value entries) or to cross-check the
//! class + reason (exception entries), and the consuming test's per-tag
//! projection must mirror it. No human authors `expected_value` -- OTP does.
//!
//! This is the reusable harness the other runtime-shaped spot-check generators
//! (process / mailbox / gc / ...) and the lists `ho_only` rows need: an
//! `oracle_tag` entry whose canonical input + projection round-trips through a
//! single OTP expression. See the oracle module doc (`mod.rs`).
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every non-curated `expected_value` string, rendered
//!   via the shared `dream_oracle_fmt:fmt/1` (numeric / binary notation,
//!   byte-stable + UTF-8-safe). A no-op regeneration replaces any hand edit with
//!   OTP's output.
//! - **Cross-checked against OTP**: for an exception entry the generator
//!   confirms OTP raises the committed `expected_exception` class (and the
//!   `expected_reason` term when the entry pins one), erroring loudly on drift.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons (`name` / `function` / `arity` / `args` / `oracle_tag`
//!   / `otp_expr`), and `[provenance].generated_at`.
//!
//! # The `curated` carve-out (ADR 0008 amendment)
//!
//! Higher-order BIFs (`map/2` / `fold/3` / `filter/2`) carry
//! `oracle_tag = "ho_skip"`: their argument is a `fun` closure that the TOML does
//! NOT store (it lives in the consuming test + the spot-check below), so the
//! `otp_expr` path cannot reconstruct the call. They are the canonical `curated`
//! case: the generator does NOT author their value from `otp_expr`; instead a
//! small set of spot-checks confirms the committed HO values against OTP. Closing
//! this residual needs the interp-driven HO harness tracked in the backlog (the
//! same residual the lists `ho_only` entries track).

use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed maps oracle path, relative to the workspace root.
const MAPS_ORACLE_REL: &str = "crates/dreamvm-bif-maps/tests/oracles/maps_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct MapsEntry {
    name: String,
    /// The `oracle_tag` routing key; `ho_skip` marks the curated HO carve-out.
    oracle_tag: Option<String>,
    /// The canonical OTP expression: constructs the input, calls the BIF, and
    /// applies the projection. `None` for curated (`ho_skip`) entries.
    otp_expr: Option<String>,
}

impl MapsEntry {
    /// True if this entry is the curated carve-out (an HO BIF with no `otp_expr`).
    fn curated(&self) -> bool {
        self.oracle_tag.as_deref() == Some("ho_skip")
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct MapsFile {
    entries: Vec<MapsEntry>,
}

/// What OTP produced for one entry: a value rendering, or a caught class+reason.
enum Captured {
    Value(String),
    Exception { class: String, reason: String },
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<MapsFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed maps oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed maps oracle has no [[entries]] array")?;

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
        entries.push(MapsEntry {
            name,
            oracle_tag,
            otp_expr,
        });
    }
    Ok(MapsFile { entries })
}

/// Fully regenerate the maps oracle TOML from the pinned OTP and write it.
pub fn gen_maps_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_maps_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(MAPS_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-maps-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed maps oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_maps_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_maps_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(MAPS_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-maps-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "maps oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-maps-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` once but
/// writes nothing -- both the write and verify paths build on this.
fn build_maps_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(MAPS_ORACLE_REL);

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
/// Positional (not name) keying matches the lists/bif regenerators: it is robust
/// to any future duplicate `name` value and keeps the renderer's walk in lock-
/// step with the captured map.
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &MapsFile,
) -> Result<std::collections::HashMap<usize, Captured>, String> {
    // One program: for each non-curated entry print "IDX|VAL|<term>" on a value,
    // or "IDX|EXC|<class>|<reason>" on a caught exception. The reason is rendered
    // via the canonical formatter too, so a `{badmap, 99}`-shaped reason term is
    // byte-stable numeric notation (matching the committed expected_reason).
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
            "io:format(\"{idx}|\", []), \
             (fun() -> try {expr} of V__ -> \
             io:format(\"VAL|~s~n\", [dream_oracle_fmt:fmt(V__)]) \
             catch C__:R__ -> io:format(\"EXC|~p|~s~n\", [C__, dream_oracle_fmt:fmt(R__)]) end end)(), ",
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
        .map_err(|e| format!("spawning erl -noshell for maps oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut captured: std::collections::HashMap<usize, Captured> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (idx_str, rest) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("transcript line {line:?} has a non-numeric index"))?;
        if let Some(term) = rest.strip_prefix("VAL|") {
            captured.insert(idx, Captured::Value(term.to_string()));
        } else if let Some(exc) = rest.strip_prefix("EXC|") {
            // exc is "<class>|<reason>"; the reason is the canonical formatter's
            // rendering of the caught reason term.
            let (class, reason) = exc
                .split_once('|')
                .ok_or_else(|| format!("exception transcript line {line:?} missing reason"))?;
            captured.insert(
                idx,
                Captured::Exception {
                    class: class.to_string(),
                    reason: reason.to_string(),
                },
            );
        } else {
            return Err(format!("transcript line {line:?} missing VAL|/EXC| tag"));
        }
    }
    Ok(captured)
}

/// Re-emit the committed file, substituting `expected_value` with OTP's authored
/// output. The header, comment blocks, entry skeletons (`oracle_tag`,
/// `otp_expr`), and exception class/reason are read through verbatim, so a no-op
/// regeneration is byte-stable except for value lines authored from OTP. Curated
/// (`ho_skip`) entries are read through entirely. Exception entries are
/// cross-checked against OTP.
///
/// Entries are matched to their OTP capture by *position* (not name): the
/// renderer counts `[[entries]]` blocks (one per `name = ` line) and uses that
/// index into `parsed.entries`.
fn render_toml(
    committed: &str,
    parsed: &MapsFile,
    captured: &std::collections::HashMap<usize, Captured>,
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
        {
            let name = &entry.name;
            if trimmed.starts_with("expected_value = ") {
                let cap = captured
                    .get(&idx)
                    .ok_or_else(|| format!("entry {name:?}: no OTP capture for expected_value"))?;
                let value = match cap {
                    Captured::Value(v) => v,
                    Captured::Exception { class, reason } => {
                        return Err(format!(
                            "entry {name:?}: committed as a value entry but OTP raised \
                             {class}:{reason}. The otp_expr drifted; review (ADR 0008)."
                        ));
                    }
                };
                out.push_str(&format!("expected_value = \"{}\"\n", toml_escape(value)));
                continue;
            }
            // Cross-check the committed exception class against OTP's.
            if let Some(committed_class) = trimmed
                .strip_prefix("expected_exception = \"")
                .and_then(|r| r.split('"').next())
            {
                cross_check_exception(name, idx, committed_class, captured)?;
            }
            // Author the exception reason term from OTP's caught reason (rendered
            // via the canonical formatter, so it is byte-stable numeric notation).
            // The DREAM-side `parse_term_notation` is whitespace-tolerant, so the
            // authored `{badmap,99}` matches DREAM's reason term regardless.
            if trimmed.starts_with("expected_reason = ") {
                match captured.get(&idx) {
                    Some(Captured::Exception { reason, .. }) => {
                        out.push_str(&format!("expected_reason = \"{}\"\n", toml_escape(reason)));
                        continue;
                    }
                    Some(Captured::Value(v)) => {
                        return Err(format!(
                            "entry {name:?}: pins an expected_reason but OTP returned value \
                             {v:?} (no exception). The otp_expr drifted (ADR 0008)."
                        ));
                    }
                    None => {
                        return Err(format!(
                            "entry {name:?}: pins an expected_reason but has no OTP capture."
                        ));
                    }
                }
            }
        }

        out.push_str(line);
        out.push('\n');
    }

    Ok(out)
}

/// Cross-check a committed exception class against OTP's caught class, erroring
/// on drift (a value-vs-exception mismatch or a class mismatch).
fn cross_check_exception(
    name: &str,
    idx: usize,
    committed_class: &str,
    captured: &std::collections::HashMap<usize, Captured>,
) -> Result<(), String> {
    match captured.get(&idx) {
        Some(Captured::Exception { class, .. }) if class != committed_class => Err(format!(
            "entry {name:?}: committed exception class {committed_class:?} but OTP raised \
             class {class:?}. Fix the oracle, not OTP (ADR 0008)."
        )),
        Some(Captured::Value(v)) => Err(format!(
            "entry {name:?}: committed as an exception entry but OTP returned value {v:?}. \
             The otp_expr drifted (ADR 0008)."
        )),
        _ => Ok(()),
    }
}

/// Escape a captured term for embedding in a double-quoted TOML basic string.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
