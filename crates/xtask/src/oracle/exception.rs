//! `gen-exception-oracle` subcommand: fully regenerate the committed
//! `dreamvm-error` exception oracle by driving the pinned OTP toolchain.
//!
//! # What it does
//!
//! Like `gen-asn1-oracle` (and unlike the legacy spot-check generators), this
//! one drives the pinned OTP over the *entire committed input set* and rewrites
//! `crates/dreamvm-error/tests/oracles/exception_oracle.toml` from OTP's actual
//! output -- the generator, not a human, authors every reproducible entry. That
//! satisfies the ADR 0008 amendment ("Generator must regenerate; a narrow
//! `curated` carve-out is the only exception").
//!
//! Each entry names an inline Erlang expression that raises a known exception
//! class, catches it, and prints the reason term via `io:format("~p~n", [R])`.
//! The printed term is the canonical OTP reason a `try`/`catch` handler sees.
//! The generator captures it and re-emits the oracle deterministically.
//!
//! # Reproducibility vs the `curated` carve-out
//!
//! Every exception scenario here is *reproducible*: its reason term is a
//! deterministic function of the trigger expression OTP evaluates. The one
//! caveat is `badarity`, whose reason is `{badarity, {Fun, Args}}` with an
//! opaque `Fun` term that varies across compiles. Rather than hand-curate it,
//! the generator pins only the reproducible part -- the args list -- via the
//! `opaque_fun = true` marker the DREAM-side test already honours. So no entry
//! needs the `curated = true` carve-out; the mechanism exists (see `Scenario`)
//! for any genuinely-non-reproducible entry a future bump introduces.
//!
//! # Byte-stable provenance
//!
//! The `[provenance].generated_at` timestamp is read through from the committed
//! file and re-emitted verbatim, so a no-op regeneration is byte-identical (no
//! spurious timestamp churn) and the verify mode -- used by `gen-all-oracles`
//! -- can compare byte-for-byte. Bump it deliberately when the OTP pin changes.
//!
//! The DREAM-side oracle test (`tests/oracle.rs`) replays every entry against
//! DREAM's `Exception` constructors and asserts the class + reason shape.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// The committed exception oracle path, relative to the workspace root.
const EXCEPTION_ORACLE_REL: &str = "crates/dreamvm-error/tests/oracles/exception_oracle.toml";

/// A single exception scenario in the oracle.
struct Scenario {
    /// Stable entry name; drives the DREAM-side constructor mapping.
    name: &'static str,
    /// Exception class atom: `error`, `exit`, or `throw`.
    class: &'static str,
    /// Inline Erlang expression (a single `try ... end`) evaluated under
    /// `erl -noshell`. It raises, catches, and prints exactly the reason term
    /// (or, for `opaque_fun`, the reproducible projection of it) via
    /// `io:format("~p~n", [...])`. The generator wraps it in a fun and supplies
    /// the surrounding sequencing + `halt(0)`.
    expr: &'static str,
    /// Human-readable doc lines for the entry's comment block: the OTP
    /// expression and the `erts` source citation. Each becomes a `# ...` line.
    doc: &'static [&'static str],
    /// `badarity` only: the captured reason is the args projection, not the
    /// full `{badarity, {Fun, Args}}` term (the fun is opaque across compiles).
    /// The generator wraps the captured args list as `{badarity, {_, Args}}`
    /// and emits `opaque_fun = true`.
    opaque_fun: bool,
    /// Genuinely-non-reproducible carve-out (ADR 0008 amendment): when set, the
    /// generator does NOT drive OTP for this entry and instead emits the
    /// human-authored `reason` verbatim with `curated = true` + this reason.
    /// `None` is the common case -- the entry is regenerated from OTP.
    curated: Option<CuratedEntry>,
}

/// A hand-authored, non-reproducible oracle entry (ADR 0008 `curated` carve-out).
struct CuratedEntry {
    /// The reason term, authored by a human against OTP.
    reason: &'static str,
    /// Why this entry cannot be mechanically regenerated. Must name a real
    /// non-reproducibility, not "the generator does not cover it yet".
    curated_reason: &'static str,
}

/// The full committed scenario table. Order is the emitted-file order.
fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "badarg",
            class: "error",
            expr: "try erlang:error(badarg) catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "badarg -- argument failed a type or shape check.",
                "",
                "OTP source: erts/emulator/beam/error.h (EXC_BADARG, index 3).",
                "expand_error_value: error_atom[3] = am_badarg (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "badarith",
            class: "error",
            expr: "try (fun() -> 1 div 0 end)() catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "badarith -- arithmetic on a non-numeric value.",
                "",
                "OTP source: erts/emulator/beam/error.h (EXC_BADARITH, index 4).",
                "expand_error_value: error_atom[4] = am_badarith (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "badmatch",
            class: "error",
            expr: "try (fun() -> X = 1, Y = 2, X = Y end)() \
                   catch error:R -> io:format(\"~p~n\", [R]) end",
            doc: &[
                "badmatch -- pattern-match failure on a value.",
                "",
                "The full reason is {badmatch, 2}; 2 is the offending value.",
                "OTP source: erts/emulator/beam/error.h (EXC_BADMATCH, index 5).",
                "expand_error_value: TUPLE2(am_badmatch, fvalue) (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "function_clause",
            class: "error",
            expr: "try erlang:error(function_clause) catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "function_clause -- no function clause matched the arguments.",
                "",
                "OTP source: erts/emulator/beam/error.h (EXC_FUNCTION_CLAUSE, index 6).",
                "expand_error_value: error_atom[6] = am_function_clause (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "case_clause",
            class: "error",
            expr: "try (fun() -> case 1 of 2 -> ok end end)() \
                   catch error:R -> io:format(\"~p~n\", [R]) end",
            doc: &[
                "case_clause -- no case clause matched the scrutinised value.",
                "",
                "The full reason is {case_clause, 1}; 1 is the unmatched value.",
                "OTP source: erts/emulator/beam/error.h (EXC_CASE_CLAUSE, index 7).",
                "expand_error_value: TUPLE2(am_case_clause, fvalue) (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "if_clause",
            class: "error",
            expr: "try erlang:error(if_clause) catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "if_clause -- no if guard evaluated to true.",
                "",
                "OTP source: erts/emulator/beam/error.h (EXC_IF_CLAUSE, index 8).",
                "expand_error_value: error_atom[8] = am_if_clause (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "undef",
            class: "error",
            expr: "try erlang:error(undef) catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "undef -- undefined function (raw fvalue visible to try/catch).",
                "",
                "The formatted crash report wraps this in {undef, [{M,F,A,[]}]} via",
                "error_handler, but the raw value caught by try/catch is the bare atom.",
                "OTP source: erts/emulator/beam/error.h (EXC_UNDEF, index 9).",
                "expand_error_value: error_atom[9] = am_undef (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "badfun",
            class: "error",
            expr: "try erlang:apply(42, []) catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "badfun -- attempted to call a non-fun value.",
                "",
                "The full reason is {badfun, 42}; 42 is the non-fun value.",
                "OTP source: erts/emulator/beam/error.h (EXC_BADFUN, index 10).",
                "expand_error_value: TUPLE2(am_badfun, fvalue) (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
        Scenario {
            name: "badarity_args",
            class: "error",
            // Print only the args list; the fun term inside {badarity,{Fun,Args}}
            // is opaque across compiles. The generator wraps it back into the
            // {badarity, {_, Args}} shape the DREAM-side test pins.
            expr: "try erlang:apply(fun(X) -> X end, [1,2]) \
                   catch error:{badarity, {_Fun, Args}} -> \
                   io:format(\"~p~n\", [Args]) end",
            doc: &[
                "badarity -- fun applied at wrong arity.",
                "",
                "The full reason is {badarity, {Fun, [1,2]}}; the fun term is opaque",
                "across compiles, so this entry pins only the outer tag and the args",
                "list shape. The DREAM-side test matches error:{badarity, {_, [1,2]}}.",
                "OTP source: erts/emulator/beam/error.h (EXC_BADARITY, index 11);",
                "beam_common.c: fvalue = {Fun, Args}.",
            ],
            opaque_fun: true,
            curated: None,
        },
        Scenario {
            name: "system_limit",
            class: "error",
            expr: "try erlang:error(system_limit) catch error:R -> \
                   io:format(\"~p~n\", [R]) end",
            doc: &[
                "system_limit -- a runtime resource limit was exceeded.",
                "",
                "OTP source: erts/emulator/beam/error.h (EXC_SYSTEM_LIMIT, index 15).",
                "expand_error_value: error_atom[15] = am_system_limit (beam_common.c).",
            ],
            opaque_fun: false,
            curated: None,
        },
    ]
}

/// Fully regenerate the exception oracle TOML from the pinned OTP and write it.
pub fn gen_exception_oracle() -> Result<(), String> {
    let (toml, otp_version, n) = build_exception_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(EXCEPTION_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-exception-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed exception oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_exception_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_exception_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(EXCEPTION_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-exception-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "exception oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-exception-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over the scenario table and render the oracle TOML in
/// memory. Returns `(toml, otp_version, entry_count)`. Spawns `erl` but writes
/// nothing -- both the write and verify paths build on this.
fn build_exception_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(EXCEPTION_ORACLE_REL);

    // Preserve the committed `generated_at` so a no-op regeneration is
    // byte-identical (no spurious timestamp churn). Bump it deliberately when
    // the OTP pin moves. Falls back to a fixed value if the file is absent.
    let generated_at = read_committed_generated_at(&oracle_path)
        .unwrap_or_else(|| "2026-06-06T00:00:00Z".to_string());

    let scenarios = scenarios();

    // Build a single program that prints "NAME|<reason>" for each reproducible
    // scenario. Each scenario is a self-contained fun so `erl -eval`'s
    // single-statement-sequence scoping never rebinds a variable.
    let mut prog = String::new();
    for s in &scenarios {
        if s.curated.is_some() {
            // Curated entries are hand-authored and not driven through OTP.
            continue;
        }
        // Wrap each scenario's expression in a fun so `R`, `X`, etc. stay local.
        prog.push_str(&format!(
            "io:format(\"{}|\", []), (fun() -> {} end)(), ",
            s.name, s.expr
        ));
    }
    prog.push_str("halt(0).");

    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &prog])
        .output()
        .map_err(|e| format!("spawning erl -noshell for exception oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    // Parse the transcript: each scenario prints "NAME|" then its reason term
    // (which itself ends with a newline from io:format("~p~n", ...)). Because
    // the "NAME|" prefix has no trailing newline, every line is exactly one
    // captured scenario: "<name>|<reason>".
    let mut captured: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (name, reason) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        captured.insert(name.to_string(), reason.to_string());
    }

    let toml = render_toml(&otp_version, &generated_at, &scenarios, &captured)?;
    Ok((toml, otp_version, scenarios.len()))
}

/// Read the committed `[provenance].generated_at` value, if the file exists and
/// carries one. Returns `None` on any absence so the caller can fall back.
fn read_committed_generated_at(oracle_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(oracle_path).ok()?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    value
        .get("provenance")?
        .get("generated_at")?
        .as_str()
        .map(str::to_string)
}

/// Render the oracle TOML deterministically from the OTP transcript.
fn render_toml(
    otp_version: &str,
    generated_at: &str,
    scenarios: &[Scenario],
    captured: &std::collections::HashMap<String, String>,
) -> Result<String, String> {
    let mut s = String::new();
    s.push_str(&format!(
        "# Differential oracle for dreamvm-error exception constructors.\n\
         #\n\
         # GENERATED FILE -- do not hand-edit. Produced by\n\
         #   cargo xtask gen-exception-oracle\n\
         # which drives OTP {otp}: each entry's reason is captured from\n\
         #   try <expr> catch Class:R -> io:format(\"~p~n\", [R]) end\n\
         # so the committed value is OTP's actual output, not a transcription.\n\
         #\n\
         # IMPORTANT: oracle values are the committed proof. If DREAM diverges,\n\
         # fix DREAM, not the value. On an OTP bump, re-run the command above\n\
         # and bump [provenance].generated_at deliberately. See ADR 0008.\n\
         #\n\
         # The class field is \"error\", \"exit\", or \"throw\". The reason field is\n\
         # the term printed for R in the try/catch above.\n\
         \n\
         [provenance]\n\
         otp_version = \"{otp}\"\n\
         generated_at = \"{gen_at}\"\n\
         xtask_command = \"cargo xtask gen-exception-oracle\"\n\n",
        otp = otp_version,
        gen_at = generated_at,
    ));

    for sc in scenarios {
        // Comment block.
        s.push_str(
            "# ---------------------------------------------------------------------------\n",
        );
        for line in sc.doc {
            if line.is_empty() {
                s.push_str("#\n");
            } else {
                s.push_str(&format!("# {line}\n"));
            }
        }
        s.push_str(
            "# ---------------------------------------------------------------------------\n\n",
        );

        s.push_str("[[entries]]\n");
        s.push_str(&format!("name = \"{}\"\n", sc.name));
        s.push_str(&format!("class = \"{}\"\n", sc.class));

        let reason = if let Some(curated) = &sc.curated {
            // Hand-authored, non-reproducible entry (ADR 0008 carve-out).
            curated.reason.to_string()
        } else {
            let raw = captured
                .get(sc.name)
                .ok_or_else(|| format!("missing OTP reason for scenario {}", sc.name))?;
            if sc.opaque_fun {
                // `raw` is the captured args list (e.g. "[1,2]"); wrap it back
                // into the {badarity, {_, Args}} shape the DREAM test pins. The
                // args list keeps OTP's exact print form (no re-spacing) so the
                // committed value is faithful to OTP, not a transcription.
                format!("{{badarity, {{_, {raw}}}}}")
            } else {
                // Emit OTP's exact `~p` output verbatim -- no re-spacing. The
                // committed value is OTP's actual output, the strongest form of
                // the ADR 0008 "generator authors the value" rule. The DREAM
                // oracle test asserts the reason structurally (not by string),
                // so spacing is irrelevant to it.
                raw.trim().to_string()
            }
        };
        s.push_str(&format!("reason = \"{reason}\"\n"));

        if sc.opaque_fun {
            s.push_str("opaque_fun = true\n");
        }
        if let Some(curated) = &sc.curated {
            s.push_str("curated = true\n");
            s.push_str(&format!(
                "curated_reason = \"{}\"\n",
                curated.curated_reason
            ));
        }
        s.push('\n');
    }

    Ok(s)
}
