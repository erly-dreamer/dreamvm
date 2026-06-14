//! `gen-bif-oracle` subcommand: fully regenerate the committed BIF oracle by
//! driving the pinned OTP toolchain over each entry's `erlang:Function(Args)`.
//!
//! # What it does
//!
//! Like `gen-exception-oracle` / `gen-interp-oracle` (and unlike the legacy
//! spot-check probe), this command drives the pinned OTP over the *entire
//! committed input set* and authors every reproducible entry's value from OTP's
//! actual output -- the generator, not a human, owns each value. That satisfies
//! the ADR 0008 amendment ("Generator must regenerate; a narrow `curated`
//! carve-out is the only exception").
//!
//! Each entry names an `erlang:` function (`function`, possibly an operator such
//! as `+` / `=:=` / `div`) and an argument vector (`args`) in Erlang term
//! notation. The generator evaluates `erlang:'Function'(Args)` under `erl
//! -noshell`, capturing OTP's canonical rendering of the result for a value
//! entry or the caught `Class` for an exception entry. The captured value is
//! what the oracle commits -- C BEAM's actual output, the strongest form of the
//! ADR 0008 "generator authors the value" rule.
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every `expected_value` string. A no-op
//!   regeneration replaces hand edits with OTP's output.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons (`name` / `function` / `args` / `oracle_tag` / the
//!   `expected_exception` *class*), and `[provenance].generated_at`. Comments
//!   are provenance prose, not the machine-derived value.
//!
//! For an exception entry the oracle pins only the class (the DREAM-side test
//! asserts `Err(_)`; class-level reason assertion is deferred). The generator
//! cross-checks OTP's caught class against the committed class and errors loudly
//! on a mismatch, but there is no `expected_value` to author for those entries.
//!
//! # The `curated` carve-out (ADR 0008 amendment)
//!
//! Process-aware BIFs (`self` / `spawn` / `link` / `monitor` / `send` /
//! `exit` / `process_flag` / `demonitor` / `cancel_timer` ...) carry an
//! `oracle_tag` of `"pid_result"` or `"process_bif"`: they live in
//! `ProcessBifTable`, return non-deterministic identities (pids, refs) or have
//! side effects, and their args use DREAM placeholders (`Pid(0)`) that are not
//! valid Erlang. The BifTable oracle test already skips them (they are verified
//! by the process oracle at the DREAM level). They are the canonical `curated`
//! case: the generator does NOT drive OTP for a tagged entry and reads its value
//! through verbatim. A non-tagged entry's value always comes from OTP.

use std::collections::HashMap;
use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed BIF oracle path, relative to the workspace root.
const BIF_ORACLE_REL: &str = "crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct BifEntry {
    name: String,
    function: String,
    args: Vec<String>,
    /// Process-aware BIFs carry `"pid_result"` / `"process_bif"`. Any non-empty
    /// `oracle_tag` is the `curated` carve-out: the value is read through, not
    /// driven through OTP (the call is non-deterministic / not valid Erlang).
    oracle_tag: Option<String>,
}

impl BifEntry {
    /// True if this entry is the curated carve-out (a tagged process BIF).
    fn curated(&self) -> bool {
        self.oracle_tag.is_some()
    }
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct BifFile {
    entries: Vec<BifEntry>,
}

/// What OTP produced for one entry: a value rendering, or a caught class.
enum Captured {
    Value(String),
    Exception { class: String },
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<BifFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed BIF oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed BIF oracle has no [[entries]] array")?;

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
        let oracle_tag = raw
            .get("oracle_tag")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(BifEntry {
            name,
            function,
            args,
            oracle_tag,
        });
    }
    Ok(BifFile { entries })
}

/// Fully regenerate the BIF oracle TOML from the pinned OTP and write it.
pub fn gen_bif_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_bif_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(BIF_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-bif-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed BIF oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_bif_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_bif_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(BIF_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-bif-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "BIF oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-bif-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated entry and render the oracle TOML
/// in memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` once but
/// writes nothing -- both the write and verify paths build on this.
fn build_bif_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(BIF_ORACLE_REL);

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
/// record OTP's output keyed by entry name.
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &BifFile,
) -> Result<HashMap<String, Captured>, String> {
    // One program: for each entry print "NAME|VAL|<term>" on a value, or
    // "NAME|EXC|<class>" on a caught exception. The "NAME|" prefix has no
    // trailing newline; the io:format adds exactly one, so every transcript line
    // is one captured entry.
    //
    // The call goes through `apply(erlang, 'F', [Args])` rather than the direct
    // `erlang:F(Args)` form for two reasons: (1) it quotes the function atom
    // uniformly, so operators (`+`, `=:=`, `div`) work without special-casing;
    // (2) it bypasses the compiler's compile-time `is_record/2,3` macro
    // expansion -- a direct `erlang:is_record(T, foo)` with a literal tag is
    // rewritten into a record guard that needs a `-record(foo, ...)` definition
    // and crashes under `erl -eval`, whereas the runtime BIF via `apply` does
    // exactly what the DREAM BifTable does.
    let mut prog = String::new();
    for e in &parsed.entries {
        if e.curated() {
            continue;
        }
        let call = format!("apply(erlang, '{}', [{}])", e.function, e.args.join(", "));
        prog.push_str(&format!(
            "io:format(\"{name}|\", []), \
             (fun() -> try {call} of V__ -> \
             io:format(\"VAL|~s~n\", [dream_oracle_fmt:fmt(V__)]) \
             catch C__:_R__ -> io:format(\"EXC|~p~n\", [C__]) end end)(), ",
            name = e.name,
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
        .map_err(|e| format!("spawning erl -noshell for BIF oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut captured: HashMap<String, Captured> = HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (name, rest) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        if let Some(term) = rest.strip_prefix("VAL|") {
            captured.insert(name.to_string(), Captured::Value(term.to_string()));
        } else if let Some(class) = rest.strip_prefix("EXC|") {
            captured.insert(
                name.to_string(),
                Captured::Exception {
                    class: class.to_string(),
                },
            );
        } else {
            return Err(format!("transcript line {line:?} missing VAL|/EXC| tag"));
        }
    }
    Ok(captured)
}

/// Re-emit the committed file, substituting `expected_value` with OTP's authored
/// output. The header, comment blocks, entry skeletons, and
/// `expected_exception` class are read through verbatim, so a no-op regeneration
/// is byte-stable. Curated (`oracle_tag`) entries are read through entirely.
fn render_toml(
    committed: &str,
    parsed: &BifFile,
    captured: &HashMap<String, Captured>,
) -> Result<String, String> {
    let by_name: HashMap<&str, &BifEntry> = parsed
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();

    let mut out = String::with_capacity(committed.len());
    let mut cur_name: Option<String> = None;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if let Some(rest) = trimmed.strip_prefix("name = \"")
            && let Some(end) = rest.find('"')
        {
            cur_name = Some(rest[..end].to_string());
        }

        if let Some(name) = cur_name.as_deref() {
            let curated = by_name.get(name).map(|e| e.curated()).unwrap_or(false);

            if !curated {
                if trimmed.starts_with("expected_value = ") {
                    let cap = captured.get(name).ok_or_else(|| {
                        format!("entry {name:?}: no OTP capture for expected_value")
                    })?;
                    let value = match cap {
                        Captured::Value(v) => v,
                        Captured::Exception { class } => {
                            return Err(format!(
                                "entry {name:?}: committed as a value entry but OTP raised \
                                 {class}. The function or args drifted; review (ADR 0008)."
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
                    match captured.get(name) {
                        Some(Captured::Exception { class }) if class != committed_class => {
                            return Err(format!(
                                "entry {name:?}: committed exception class {committed_class:?} but \
                                 OTP raised class {class:?}. Fix the oracle, not OTP (ADR 0008)."
                            ));
                        }
                        Some(Captured::Value(v)) => {
                            return Err(format!(
                                "entry {name:?}: committed as an exception entry but OTP returned \
                                 value {v:?}. The function or args drifted (ADR 0008)."
                            ));
                        }
                        _ => {}
                    }
                }
            }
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
