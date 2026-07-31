//! Erl-term oracle (erly-erl-term vs OTP erl_parse:parse_term/1)
//!
//! The probe calls erl_parse:parse_term/1 on each curated Erlang source snippet
//! and emits the resulting term as ETF hex. The Rust oracle test parses the
//! snippet with our parser, encodes the result via erly_etf::encode_with_prefix,
//! and compares byte-for-byte.
//!
//! Map entries get a structural-equality variant since ETF map encoding key
//! order is non-deterministic (OTP may reorder keys).
//!
//! ## Two kinds of entry
//!
//! A decoder that accepts input OTP rejects is as wrong as one that
//! mis-decodes input OTP accepts, and it is the direction this crate has
//! actually been caught in (`{a,}` and `<<1,>>` both parsed for a while).
//! So the corpus carries both directions, in two separate arrays that a
//! reader cannot confuse:
//!
//! - `[[input]]` -- OTP accepts. The oracle records the ETF bytes.
//! - `[[reject]]` -- OTP refuses. The oracle records where and why.
//!
//! The declaration is checked, not trusted: the generator fails if OTP
//! accepts something declared under `[[reject]]` or refuses something
//! declared under `[[input]]`. So a corpus entry cannot silently drift into
//! the other category, and a typo in a `[[input]]` source surfaces as a
//! generation failure rather than as a new negative case.
//!
//! Rejection entries carry OTP's own `error_line` / `error_col`, which the
//! Rust test asserts against our parser's reported position. That holds for
//! the structural-syntax class the corpus covers; see the corpus rule in
//! `oracles/erl-term/inputs.toml` for the boundary and its counterexample.

use serde::{Deserialize, Serialize};

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const ERL_TERM_PROBE_REL: &str = "oracles/erl-term/probe.erl";
const ERL_TERM_INPUTS_REL: &str = "oracles/erl-term/inputs.toml";
const ERL_TERM_ORACLE_REL: &str = "../erly-erl-term/tests/fixtures/erl_term_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErlTermInput {
    description: String,
    source: String,
}

/// The two arrays of `inputs.toml`, kept apart so "OTP accepts this" and
/// "OTP refuses this" are structural facts about the file rather than a
/// per-entry flag a reader has to notice.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErlTermInputs {
    input: Vec<ErlTermInput>,
    #[serde(default)]
    reject: Vec<ErlTermInput>,
}

#[derive(Serialize)]
struct ErlTermEntry {
    description: String,
    source: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoded_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_col: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// What the probe reported for one input, before it is checked against the
/// array the input was declared in.
enum ProbeResult {
    Accepted { encoded_hex: String },
    Rejected { line: u32, col: u32, reason: String },
}

fn parse_erl_term_line(input: &ErlTermInput, line: &str) -> Result<ProbeResult, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if let Some(hex) = rest.strip_prefix("ok:") {
        return Ok(ProbeResult::Accepted {
            encoded_hex: hex.to_string(),
        });
    }
    let failure = rest
        .strip_prefix("parse_error:")
        .or_else(|| rest.strip_prefix("scan_error:"))
        .ok_or_else(|| {
            format!(
                "probe output for {:?} has none of the `ok:` / `parse_error:` / \
                 `scan_error:` prefixes: {rest:?}",
                input.description
            )
        })?;
    // `<line>:<col>:<reason>`; the reason itself may contain colons.
    let mut fields = failure.splitn(3, ':');
    let parse_u32 = |what: &str, value: Option<&str>| -> Result<u32, String> {
        value
            .ok_or_else(|| {
                format!(
                    "probe failure line for {:?} has no {what}",
                    input.description
                )
            })?
            .parse::<u32>()
            .map_err(|e| {
                format!(
                    "probe {what} for {:?} is not a number: {e}",
                    input.description
                )
            })
    };
    let line = parse_u32("error line", fields.next())?;
    let col = parse_u32("error column", fields.next())?;
    let reason = fields
        .next()
        .ok_or_else(|| {
            format!(
                "probe failure line for {:?} has no reason",
                input.description
            )
        })?
        .to_string();
    Ok(ProbeResult::Rejected { line, col, reason })
}

/// Turn one probe result into an oracle entry, failing if OTP disagreed
/// with the array the input was declared in.
fn entry_for(
    input: &ErlTermInput,
    result: ProbeResult,
    expect_reject: bool,
) -> Result<ErlTermEntry, String> {
    match (result, expect_reject) {
        (ProbeResult::Accepted { encoded_hex }, false) => Ok(ErlTermEntry {
            description: input.description.clone(),
            source: input.source.clone(),
            outcome: "ok",
            encoded_hex: Some(encoded_hex),
            error_line: None,
            error_col: None,
            reason: None,
        }),
        (ProbeResult::Rejected { line, col, reason }, true) => Ok(ErlTermEntry {
            description: input.description.clone(),
            source: input.source.clone(),
            outcome: "error",
            encoded_hex: None,
            error_line: Some(line),
            error_col: Some(col),
            reason: Some(reason),
        }),
        (ProbeResult::Rejected { line, col, reason }, false) => Err(format!(
            "{:?} is declared under [[input]] but OTP rejected it \
             (source={:?}): {line}:{col} {reason}",
            input.description, input.source
        )),
        (ProbeResult::Accepted { .. }, true) => Err(format!(
            "{:?} is declared under [[reject]] but OTP accepted it (source={:?})",
            input.description, input.source
        )),
    }
}

/// Regenerate the erly-erl-term differential oracle by driving
/// `oracles/erl-term/probe.erl` over the curated Erlang source snippets in
/// `oracles/erl-term/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
pub fn gen_erl_term_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERL_TERM_PROBE_REL);
    let output = dir.join(ERL_TERM_ORACLE_REL);
    let inputs_path = dir.join(ERL_TERM_INPUTS_REL);

    let text = std::fs::read_to_string(&inputs_path)
        .map_err(|e| format!("reading {}: {e}", inputs_path.display()))?;
    let inputs: ErlTermInputs =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", inputs_path.display()))?;
    if inputs.input.is_empty() {
        return Err(format!(
            "no [[input]] entries declared in {}; refusing to write empty oracle",
            inputs_path.display()
        ));
    }

    // `expect_reject` rides alongside each input so the checked declaration
    // survives the flattening into one probe run.
    let all: Vec<(&ErlTermInput, bool)> = inputs
        .input
        .iter()
        .map(|i| (i, false))
        .chain(inputs.reject.iter().map(|i| (i, true)))
        .collect();

    // The probe expects `<description>\t<source>` per line.
    let stdin_lines: Vec<String> = all
        .iter()
        .map(|(i, _)| format!("{}\t{}", i.description, i.source))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ErlTermEntry> = all
        .iter()
        .zip(&lines)
        .map(|((input, expect_reject), line)| {
            entry_for(input, parse_erl_term_line(input, line)?, *expect_reject)
        })
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# erl_term_oracle.toml -- committed differential oracle for erly-erl-term\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-erl-term-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erl-term/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erl-term/inputs.toml\n\
         #\n\
         # Every entry carries an `outcome`, so a reader never has to infer\n\
         # from a missing field whether OTP accepted the source or whether\n\
         # the case is simply not covered yet.\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the input case\n\
         #   source       -- Erlang source text fed to erl_parse:parse_term/1\n\
         #   outcome      -- \"ok\" (OTP accepted) or \"error\" (OTP refused)\n\
         #   encoded_hex  -- (ok) hex of term_to_binary(Term) (includes 131 prefix)\n\
         #   error_line   -- (error) line OTP reported, 1-based\n\
         #   error_col    -- (error) column OTP reported, 1-based, counting the\n\
         #                   trailing '.' the probe appends\n\
         #   reason       -- (error) format_error/1 text; recorded for the reader,\n\
         #                   not asserted (our diagnostics are our own wording)\n\
         #\n\
         # Note: entries whose source contains a map literal are asserted\n\
         # structurally (decode both sides, compare Term values) rather than\n\
         # byte-for-byte, since OTP may emit map keys in a different order than\n\
         # our encoder.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} erl-term oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Regenerate the erly-release test fixture tarballs.
///
/// At v0.1 this invokes `cargo build -p erly-release` after deleting the
/// existing fixture files so that `build.rs` regenerates them. No OTP
/// required. See `crates/erly-release/tests/fixtures/README.md`.
pub fn gen_release_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join("crates/erly-release/tests/fixtures");

    // Delete existing fixture tarballs so build.rs regenerates them.
    for name in &["minimal_release.tar", "comprehensive_release.tar.gz"] {
        let path = fixtures_dir.join(name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("removing {}: {e}", path.display()))?;
            eprintln!("removed {}", path.display());
        }
    }

    // Trigger a build of erly-release; build.rs will regenerate the fixtures.
    let status = std::process::Command::new("cargo")
        .args(["build", "-p", "erly-release"])
        .current_dir(&workspace_root)
        .status()
        .map_err(|e| format!("spawning cargo build: {e}"))?;

    if !status.success() {
        return Err(format!(
            "cargo build -p erly-release failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("release fixtures regenerated in {}", fixtures_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ErlTermInput, ProbeResult, entry_for, parse_erl_term_line};

    fn input(description: &str, source: &str) -> ErlTermInput {
        ErlTermInput {
            description: description.to_string(),
            source: source.to_string(),
        }
    }

    #[test]
    fn erl_term_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"42\"\ntypo = 1\n";
        let result: Result<ErlTermInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ErlTermInput must reject unknown field");
    }

    #[test]
    fn parses_an_accepted_probe_line() {
        let i = input("integer: 42", "42");
        match parse_erl_term_line(&i, "integer: 42\tok:836140").unwrap() {
            ProbeResult::Accepted { encoded_hex } => assert_eq!(encoded_hex, "836140"),
            ProbeResult::Rejected { .. } => panic!("expected Accepted"),
        }
    }

    #[test]
    fn parses_a_rejection_whose_reason_contains_colons() {
        let i = input("tuple: trailing comma", "{a,}");
        let line = "tuple: trailing comma\tparse_error:1:4:syntax error before: '}'";
        match parse_erl_term_line(&i, line).unwrap() {
            ProbeResult::Rejected { line, col, reason } => {
                assert_eq!((line, col), (1, 4));
                assert_eq!(reason, "syntax error before: '}'");
            }
            ProbeResult::Accepted { .. } => panic!("expected Rejected"),
        }
    }

    #[test]
    fn parses_a_scan_error_the_same_way() {
        let i = input("string: unterminated", "\"abc");
        let line = "string: unterminated\tscan_error:1:2:unterminated string";
        assert!(matches!(
            parse_erl_term_line(&i, line).unwrap(),
            ProbeResult::Rejected {
                line: 1,
                col: 2,
                ..
            }
        ));
    }

    #[test]
    fn probe_line_without_a_known_prefix_is_an_error() {
        let i = input("t", "42");
        assert!(parse_erl_term_line(&i, "t\t836140").is_err());
    }

    #[test]
    fn declaring_an_accepted_source_under_reject_fails_generation() {
        let i = input("tuple: empty", "{}");
        let result = entry_for(
            &i,
            ProbeResult::Accepted {
                encoded_hex: "836800".into(),
            },
            true,
        );
        assert!(
            result.is_err(),
            "an [[reject]] entry OTP accepts must fail generation"
        );
    }

    #[test]
    fn declaring_a_rejected_source_under_input_fails_generation() {
        let i = input("tuple: trailing comma", "{a,}");
        let result = entry_for(
            &i,
            ProbeResult::Rejected {
                line: 1,
                col: 4,
                reason: "syntax error before: '}'".into(),
            },
            false,
        );
        assert!(
            result.is_err(),
            "an [[input]] entry OTP rejects must fail generation"
        );
    }
}
