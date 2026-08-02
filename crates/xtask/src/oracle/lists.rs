//! `gen-lists-oracle` subcommand: fully regenerate the committed lists oracle by
//! driving the pinned OTP toolchain over each entry's `lists:Function(Args)`.
//!
//! # What it does
//!
//! Like `gen-bif-oracle` / `gen-exception-oracle` (and unlike the legacy
//! spot-check probe), this command drives the pinned OTP over the *entire
//! committed input set* and authors every reproducible entry's value from OTP's
//! actual output -- the generator, not a human, owns each value. That satisfies
//! the ADR 0008 amendment ("Generator must regenerate; a narrow `curated`
//! carve-out is the only exception").
//!
//! Each entry names a `lists:` function and an argument vector (`args`) in
//! Erlang term notation. The generator evaluates `apply(lists, 'F', [Args])`
//! under `erl -noshell`, capturing OTP's canonical rendering of the result for a
//! value entry or the caught `Class` for an exception entry. The captured value
//! is what the oracle commits -- C BEAM's actual output.
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every non-curated `expected_value` string. A no-op
//!   regeneration replaces any hand edit with OTP's output. The value is
//!   rendered via the shared `dream_oracle_fmt:fmt/1` (numeric / binary
//!   notation, byte-stable + UTF-8-safe) rather than `~p`.
//! - **Cross-checked against OTP**: for an exception entry the generator
//!   confirms OTP raises the committed `expected_exception` class (and the
//!   `expected_reason` atom when the entry pins one), erroring loudly on drift
//!   -- but there is no `expected_value` to author.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons (`name` / `function` / `args` / `ho_only` flag), and
//!   `[provenance].generated_at`. Comments are provenance prose, not the
//!   machine-derived value, so the file's structure stays stable.
//!
//! # The `curated` carve-out (ADR 0008 amendment)
//!
//! Higher-order BIFs (`map/2` / `foreach/2` / `foldl/3` / `filter/2` /
//! `sort/2` / `usort/2` / `merge/3` / `umerge/3` / `filtermap/2` / `zipwith/3`)
//! carry `ho_only = true`: their argument is a `fun` closure that the TOML does
//! NOT store (it lives in the consuming test / the `crates/dreamvm/tests/
//! ho_bif_oracle.rs` end-to-end driver), so the generic `apply(lists, 'F',
//! [Args])` path cannot reconstruct the call from `args = []`. They are the
//! canonical `curated` case: the generator does NOT drive OTP for an
//! `ho_only` entry and reads its value through verbatim. The scheduled
//! `dreamvm-test-harness/tests/lists_ho_oracle.rs` replay independently executes
//! every curated row through its exact committed closure fixture; this
//! generator's non-HO capture path remains unchanged.

use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed lists oracle path, relative to the workspace root.
const LISTS_ORACLE_REL: &str = "crates/dreamvm-bif-lists/tests/oracles/lists_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct ListsEntry {
    name: String,
    function: String,
    args: Vec<String>,
    /// Higher-order BIFs carry `ho_only = true`: their `fun` argument is not in
    /// the TOML, so they are the `curated` carve-out (value read through, not
    /// driven through OTP).
    ho_only: bool,
}

impl ListsEntry {
    /// True if this entry is the curated carve-out (an HO BIF with no stored fun).
    fn curated(&self) -> bool {
        self.ho_only
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct ListsFile {
    entries: Vec<ListsEntry>,
}

/// What OTP produced for one entry: a value rendering, or a caught class+reason.
enum Captured {
    Value(String),
    Exception { class: String, reason: String },
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<ListsFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed lists oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed lists oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let get_str = |key: &str| -> Result<String, String> {
            raw.get(key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| format!("entry missing string field {key:?}"))
        };
        let name = get_str("name")?;
        let function = get_str("function")?;
        let args = raw
            .get("args")
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("entry {name:?} missing args array"))?
            .iter()
            .map(|a| {
                a.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("entry {name:?} has a non-string arg"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ho_only = raw
            .get("ho_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        entries.push(ListsEntry {
            name,
            function,
            args,
            ho_only,
        });
    }
    Ok(ListsFile { entries })
}

/// Fully regenerate the lists oracle TOML from the pinned OTP and write it.
pub fn gen_lists_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_lists_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(LISTS_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-lists-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed lists oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_lists_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_lists_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(LISTS_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-lists-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "lists oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-lists-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` once but
/// writes nothing -- both the write and verify paths build on this.
fn build_lists_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(LISTS_ORACLE_REL);

    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let parsed = parse_entries(&committed)?;

    // Compile the canonical numeric term formatter (see compile_term_formatter).
    let fmt_dir = compile_term_formatter()?;

    let captured = drive_entries(fmt_dir.path(), &parsed)?;

    let toml = render_toml(&committed, &parsed, &captured)?;
    Ok((toml, otp_version, parsed.entries.len()))
}

/// Drive every non-curated entry through a single `erl -noshell` program and
/// record OTP's output keyed by the entry's *position* in the full entry list.
///
/// Positional (not name) keying is load-bearing: the committed oracle has a few
/// duplicate `name` values (e.g. two `append_2_basic` entries with different
/// args), so a name-keyed map would collide and mis-assign values. Each entry's
/// index is its position in `parsed.entries`; the renderer walks the same order.
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &ListsFile,
) -> Result<std::collections::HashMap<usize, Captured>, String> {
    // One program: for each non-curated entry print "IDX|VAL|<term>" on a value,
    // or "IDX|EXC|<class>|<reason>" on a caught exception. The "IDX|" prefix has
    // no trailing newline; the io:format adds exactly one, so every transcript
    // line is one captured entry.
    //
    // The call goes through `apply(lists, 'F', [Args])` (matching the BIF oracle
    // driver): it quotes the function atom uniformly and does exactly what the
    // DREAM BifTable does. The args are already valid Erlang term syntax in the
    // committed TOML, so they embed directly.
    let mut prog = String::new();
    for (idx, e) in parsed.entries.iter().enumerate() {
        if e.curated() {
            continue;
        }
        let call = format!("apply(lists, '{}', [{}])", e.function, e.args.join(", "));
        prog.push_str(&format!(
            "io:format(\"{idx}|\", []), \
             (fun() -> try {call} of V__ -> \
             io:format(\"VAL|~s~n\", [dream_oracle_fmt:fmt(V__)]) \
             catch C__:R__ -> io:format(\"EXC|~p|~p~n\", [C__, R__]) end end)(), ",
            idx = idx,
            call = call,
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
        .map_err(|e| format!("spawning erl -noshell for lists oracle generation: {e}"))?;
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
            // exc is "<class>|<reason>"; the reason is OTP's ~p of the caught
            // reason term (an atom for the cases the oracle pins).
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
/// output. The header, comment blocks, entry skeletons, and exception
/// class/reason are read through verbatim, so a no-op regeneration is byte-stable
/// except for value lines authored from OTP. Curated (`ho_only`) entries are
/// read through entirely. Exception entries are cross-checked against OTP.
///
/// Entries are matched to their OTP capture by *position* (not name): the
/// committed oracle has duplicate names, so the renderer counts `[[entries]]`
/// blocks (one per `name = ` line) and uses that index into `parsed.entries`.
fn render_toml(
    committed: &str,
    parsed: &ListsFile,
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
                             {class}:{reason}. The function or args drifted; review (ADR 0008)."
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
            // Cross-check the committed exception reason atom against OTP's.
            if let Some(committed_reason) = trimmed
                .strip_prefix("expected_reason = \"")
                .and_then(|r| r.split('"').next())
                && let Some(Captured::Exception { reason, .. }) = captured.get(&idx)
                && reason != committed_reason
            {
                return Err(format!(
                    "entry {name:?}: committed exception reason {committed_reason:?} but \
                     OTP raised reason {reason:?}. Fix the oracle, not OTP (ADR 0008)."
                ));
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
             The function or args drifted (ADR 0008)."
        )),
        _ => Ok(()),
    }
}

/// Escape a captured term for embedding in a double-quoted TOML basic string.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
