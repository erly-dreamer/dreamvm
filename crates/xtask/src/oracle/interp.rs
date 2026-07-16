//! `gen-interp-oracle` subcommand: fully regenerate the committed interp oracle
//! by driving the pinned OTP toolchain over the committed `.beam` fixtures.
//!
//! # What it does
//!
//! Like `gen-exception-oracle` (and unlike the legacy spot-check generators),
//! this command drives the pinned OTP over the *entire committed input set* and
//! authors every reproducible entry's value from OTP's actual output -- the
//! generator, not a human, owns each value. That satisfies the ADR 0008
//! amendment ("Generator must regenerate; a narrow `curated` carve-out is the
//! only exception").
//!
//! Each oracle entry names a committed fixture (`fixture`), a function
//! (`function`), and an argument vector (`args`) in Erlang term notation. The
//! generator loads the committed `.beam` fixture into `erl -noshell -pa
//! <fixtures>` and evaluates `Fixture:Function(Args)`. For a value entry it
//! captures OTP's `~p` rendering of the result; for an exception entry it
//! captures the caught `Class` and `Reason`. The captured value is what the
//! oracle commits -- C BEAM's actual output on the actual committed bytecode,
//! the strongest form of the ADR 0008 "generator authors the value" rule.
//!
//! # What is preserved vs authored
//!
//! - **Authored from OTP**: every `expected_value` and `expected_reason` string.
//!   These are the machine-derived proof; a no-op regeneration replaces hand
//!   edits with OTP's output (the "overwriting hand edits is authoritative"
//!   property the asn1 / exception generators share).
//! - **Read through verbatim**: the file header, every per-entry comment block
//!   (the human-authored OTP citations + scope prose), the entry skeletons
//!   (`name` / `fixture` / `function` / `args` / `scheduled` / the
//!   `expected_exception` *class*), and `[provenance].generated_at`. Comments
//!   are provenance prose, not the machine-derived value; reading them through
//!   keeps the single authoritative copy in the committed file rather than
//!   duplicating ~200 citation blocks into Rust source.
//!
//! Because only the value strings are re-authored -- and they are re-authored
//! from the same fixtures + pinned OTP that produced the committed values -- a
//! no-op regeneration is idempotent: running it twice yields a byte-identical
//! file, and the verify mode (used by `gen-all-oracles`) can byte-compare.
//!
//! # The `curated` carve-out (ADR 0008 amendment)
//!
//! Some entries cannot be machine-derived from a plain `Fixture:Function(Args)`
//! evaluation under `erl`:
//!
//!   - `scheduled = true` entries depend on DREAM's process/mailbox model
//!     (self-send + receive). Under `erl` the same call runs in a live process,
//!     so the *value* IS reproducible -- these are driven normally.
//!   - A `known_divergence` entry pins OTP's CORRECT value while DREAM is known
//!     to differ; its value is still OTP's, so it is driven normally.
//!   - A genuinely-non-reproducible entry (a non-deterministic value, or a
//!     DREAM-additive extension with no OTP equivalent) is marked `curated =
//!     true` in the committed file with a `curated_reason`. The generator does
//!     NOT drive OTP for such an entry and reads its value through verbatim.
//!     The current input set has no curated interp entry; the mechanism is in
//!     place for a future bump.
//!
//! The DREAM-side oracle test (`tests/oracle.rs`) replays every entry against
//! DREAM's interpreter and asserts the result structurally (via
//! `parse_term_notation`), so OTP's exact `~p` spacing is irrelevant to it.

use std::collections::HashMap;
use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed interp oracle path, relative to the workspace root.
const INTERP_ORACLE_REL: &str = "crates/dreamvm-interp/tests/oracles/interp_oracle.toml";

/// The committed fixtures directory, relative to the workspace root.
const FIXTURES_REL: &str = "crates/dreamvm-test-fixtures/fixtures";

/// A parsed oracle entry (mirrors the test's `InterpOracleEntry` schema; only
/// the fields the generator needs to drive OTP + re-author values).
///
/// Parsed from `toml::Value` rather than via serde derive so xtask does not
/// take a serde dependency just for the generator.
struct InterpEntry {
    name: String,
    fixture: String,
    function: String,
    args: Vec<String>,
    /// Genuinely-non-reproducible carve-out (ADR 0008): when `true` the
    /// generator reads this entry's value through verbatim instead of driving
    /// OTP. `curated_reason` must accompany it.
    curated: bool,
}

/// The whole committed oracle, used only to enumerate entries for the OTP drive.
struct InterpFile {
    entries: Vec<InterpEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. Missing optional fields default sensibly; a malformed entry is a hard
/// error (the committed file is the generator's own input).
fn parse_entries(committed: &str) -> Result<InterpFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed interp oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed interp oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let get_str = |key: &str| -> Result<String, String> {
            raw.get(key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| format!("entry missing string field {key:?}"))
        };
        let name = get_str("name")?;
        let fixture = get_str("fixture")?;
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
        let curated = raw
            .get("curated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        entries.push(InterpEntry {
            name,
            fixture,
            function,
            args,
            curated,
        });
    }
    Ok(InterpFile { entries })
}

/// What OTP produced for one entry: either a value (`~p` of the result) or a
/// caught exception class + reason.
enum Captured {
    Value(String),
    Exception { class: String, reason: String },
}

/// Fully regenerate the interp oracle TOML from the pinned OTP and write it.
pub fn gen_interp_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_interp_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(INTERP_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-interp-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed interp oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_interp_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_interp_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(INTERP_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-interp-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "interp oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-interp-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every committed entry and render the oracle TOML in
/// memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` (once per
/// fixture) but writes nothing -- both the write and verify paths build on this.
fn build_interp_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(INTERP_ORACLE_REL);
    let fixtures_dir = workspace_root.join(FIXTURES_REL);

    if !fixtures_dir.is_dir() {
        return Err(format!(
            "fixtures directory not found at {}; run `cargo xtask gen-fixtures` first",
            fixtures_dir.display()
        ));
    }

    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let parsed = parse_entries(&committed)?;

    // Compile the canonical numeric term formatter into a temp dir, added to
    // every fixture's code path. See `compile_term_formatter` for why `~p` alone
    // is not enough.
    let fmt_dir = compile_term_formatter()?;

    // Drive OTP per fixture (one erl spawn per fixture, all that fixture's
    // entries evaluated in a single program). Curated entries are skipped.
    let mut captured: HashMap<String, Captured> = HashMap::new();
    let mut fixtures: Vec<&str> = parsed
        .entries
        .iter()
        .filter(|e| !e.curated)
        .map(|e| e.fixture.as_str())
        .collect();
    fixtures.sort_unstable();
    fixtures.dedup();

    for fixture in fixtures {
        let entries: Vec<&InterpEntry> = parsed
            .entries
            .iter()
            .filter(|e| !e.curated && e.fixture == fixture)
            .collect();
        drive_fixture(
            &fixtures_dir,
            fmt_dir.path(),
            fixture,
            &entries,
            &mut captured,
        )?;
    }

    let toml = render_toml(&committed, &parsed, &captured)?;
    Ok((toml, otp_version, parsed.entries.len()))
}

/// Drive every (non-curated) entry of one fixture through `erl -noshell` and
/// record OTP's output keyed by entry name.
fn drive_fixture(
    fixtures_dir: &std::path::Path,
    fmt_dir: &std::path::Path,
    fixture: &str,
    entries: &[&InterpEntry],
    captured: &mut HashMap<String, Captured>,
) -> Result<(), String> {
    // Build one program that, for each entry, prints "NAME|VAL|<term>" on a
    // value, or "NAME|EXC|<class>|<reason>" on a caught exception. The "NAME|"
    // prefix has no trailing newline; the trailing io:format adds exactly one,
    // so every transcript line is exactly one captured entry.
    //
    // Both the value and the exception reason are rendered via
    // `dream_oracle_fmt:fmt/1` (the canonical numeric formatter) rather than
    // `~p` -- see `compile_formatter` for why. The class atom is plain `~p`.
    let mut prog = String::new();
    for e in entries {
        let call = format!("{}:{}({})", fixture, e.function, e.args.join(", "));
        // Wrap in a fun so each entry's bindings stay local.
        prog.push_str(&format!(
            "io:format(\"{name}|\", []), \
             (fun() -> try {call} of V__ -> \
             io:format(\"VAL|~s~n\", [dream_oracle_fmt:fmt(V__)]) \
             catch C__:R__ -> \
             io:format(\"EXC|~p|~s~n\", [C__, dream_oracle_fmt:fmt(R__)]) end end)(), ",
            name = e.name,
            call = call,
        ));
    }
    prog.push_str("halt(0).");

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--".into(),
        "erl".into(),
        "-noshell".into(),
        // Keep the general fixture directory after OTP's own code paths. It
        // contains compatibility fixtures with names such as `global`; putting
        // it first can replace a kernel module while `erl` is still booting.
        "-pz".into(),
        fixtures_dir.display().to_string(),
        "-pa".into(),
        fmt_dir.display().to_string(),
    ];
    // json_decode_unicode / json_differential call into json.beam (otp/json);
    // add it to the path (mirrors the DREAM-side test's extra
    // load_fixture("otp/json")).
    if fixture == "json_decode_unicode" || fixture == "json_differential" {
        args.push("-pa".into());
        args.push(fixtures_dir.join("otp").display().to_string());
    }
    args.push("-eval".into());
    args.push(prog);

    let out = Command::new("mise")
        .args(&args)
        .output()
        .map_err(|e| format!("spawning erl -noshell for fixture {fixture}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed for fixture {fixture} (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        // "<name>|VAL|<term>" or "<name>|EXC|<class>|<reason>".
        let (name, rest) = line
            .split_once('|')
            .ok_or_else(|| format!("fixture {fixture}: unparseable transcript line: {line:?}"))?;
        if let Some(term) = rest.strip_prefix("VAL|") {
            captured.insert(name.to_string(), Captured::Value(term.to_string()));
        } else if let Some(exc) = rest.strip_prefix("EXC|") {
            let (class, reason) = exc
                .split_once('|')
                .ok_or_else(|| format!("fixture {fixture}: unparseable EXC line: {line:?}"))?;
            captured.insert(
                name.to_string(),
                Captured::Exception {
                    class: class.to_string(),
                    reason: reason.to_string(),
                },
            );
        } else {
            return Err(format!(
                "fixture {fixture}: transcript line {line:?} missing VAL|/EXC| tag"
            ));
        }
    }

    Ok(())
}

/// Re-emit the committed file, substituting `expected_value` / `expected_reason`
/// values with OTP's authored output. The header, comment blocks, entry
/// skeletons, and `expected_exception` class are read through verbatim, so a
/// no-op regeneration is byte-stable.
///
/// The substitution is line-oriented: the committed file is the single source
/// of an entry's *shape* (which fields it carries, in what order); the
/// generator owns only the *values*. For each entry, the active OTP capture is
/// looked up by `name` (tracked as the lines are walked).
fn render_toml(
    committed: &str,
    parsed: &InterpFile,
    captured: &HashMap<String, Captured>,
) -> Result<String, String> {
    // Index entries by name for value/exception cross-checks during the walk.
    let by_name: HashMap<&str, &InterpEntry> = parsed
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();

    let mut out = String::with_capacity(committed.len());
    let mut cur_name: Option<String> = None;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        // Track the active entry by its `name = "..."` line.
        if let Some(rest) = trimmed.strip_prefix("name = \"")
            && let Some(end) = rest.find('"')
        {
            cur_name = Some(rest[..end].to_string());
        }

        // Re-author the value line from OTP's capture.
        if let Some(name) = cur_name.as_deref() {
            let entry = by_name.get(name).copied();
            let curated = entry.map(|e| e.curated).unwrap_or(false);

            if !curated {
                if trimmed.starts_with("expected_value = ") {
                    let cap = captured.get(name).ok_or_else(|| {
                        format!("entry {name:?}: no OTP capture for expected_value")
                    })?;
                    let value = match cap {
                        Captured::Value(v) => v,
                        Captured::Exception { class, reason } => {
                            return Err(format!(
                                "entry {name:?}: committed as a value entry but OTP raised \
                                 {class}:{reason}. The fixture or args drifted; review (ADR 0008)."
                            ));
                        }
                    };
                    out.push_str(&format!("expected_value = \"{}\"\n", toml_escape(value)));
                    continue;
                }
                if trimmed.starts_with("expected_reason = ") {
                    let cap = captured.get(name).ok_or_else(|| {
                        format!("entry {name:?}: no OTP capture for expected_reason")
                    })?;
                    let reason = match cap {
                        Captured::Exception { reason, .. } => reason,
                        Captured::Value(v) => {
                            return Err(format!(
                                "entry {name:?}: committed with expected_reason but OTP returned \
                                 value {v:?} (no exception). The fixture or args drifted (ADR 0008)."
                            ));
                        }
                    };
                    out.push_str(&format!("expected_reason = \"{}\"\n", toml_escape(reason)));
                    continue;
                }
                // Cross-check the committed exception class against OTP's.
                if let Some(committed_class) = trimmed
                    .strip_prefix("expected_exception = \"")
                    .and_then(|r| r.split('"').next())
                {
                    if let Some(Captured::Exception { class, .. }) = captured.get(name) {
                        if class != committed_class {
                            return Err(format!(
                                "entry {name:?}: committed exception class {committed_class:?} but \
                                 OTP raised class {class:?}. Fix the oracle, not OTP (ADR 0008)."
                            ));
                        }
                    } else if let Some(Captured::Value(v)) = captured.get(name) {
                        return Err(format!(
                            "entry {name:?}: committed as an exception entry but OTP returned \
                             value {v:?}. The fixture or args drifted (ADR 0008)."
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

/// Escape a captured term for embedding in a double-quoted TOML basic string.
/// OTP `~p` output for the terms in this oracle contains `"` (inside binaries
/// like `<<"GET">>`) and backslashes only rarely; escape both to keep the TOML
/// valid and byte-stable.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
