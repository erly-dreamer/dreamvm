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
//! Rust test asserts against our parser's reported position. That only
//! holds for the shapes where the two implementations blame the same token,
//! which is a property of *which of OTP's three failure paths* the source
//! takes -- so each `[[reject]]` entry declares the path it expects and the
//! generator checks that too:
//!
//! - `syntax` (the default) -- yecc refused the token stream.
//! - `bad_term` -- yecc parsed an expression and `normalise/1` refused it,
//!   so OTP reports `first_location(Expr)`, the start of the whole
//!   expression rather than the offending token.
//! - `scan` -- `erl_scan` refused before the parser ran.
//!
//! Nothing about `bad_term` or `scan` disqualifies an entry on its own; the
//! corpus rule in `oracles/erl-term/inputs.toml` names the sub-shapes that
//! do, and this declaration is what stops one drifting into another
//! unnoticed when OTP changes where a diagnostic is raised.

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

/// A `[[reject]]` entry: an `[[input]]` plus the OTP failure path the corpus
/// author expects it to take.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErlTermReject {
    description: String,
    source: String,
    /// Declared failure path. Omitted means [`OtpError::Syntax`], which is
    /// what the bulk of the corpus is.
    #[serde(default)]
    otp_error: OtpError,
}

/// The two arrays of `inputs.toml`, kept apart so "OTP accepts this" and
/// "OTP refuses this" are structural facts about the file rather than a
/// per-entry flag a reader has to notice.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErlTermInputs {
    input: Vec<ErlTermInput>,
    #[serde(default)]
    reject: Vec<ErlTermReject>,
}

/// Which of `erl_parse:parse_term/1`'s three failure paths a source takes.
///
/// The distinction decides whether OTP blames the offending token, so it
/// decides whether the Rust test's position assertion is meaningful -- see
/// the corpus rule in `oracles/erl-term/inputs.toml`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OtpError {
    /// yecc refused the token stream: `syntax error before: <token>`.
    #[default]
    Syntax,
    /// yecc built an expression and `normalise/1` refused it. OTP reports
    /// `first_location(Expr)` (erl_parse.yrl:1494), the start of the whole
    /// expression rather than the token that made it not-a-term.
    BadTerm,
    /// `erl_scan` refused before the parser ran.
    Scan,
}

impl OtpError {
    fn as_str(self) -> &'static str {
        match self {
            OtpError::Syntax => "syntax",
            OtpError::BadTerm => "bad_term",
            OtpError::Scan => "scan",
        }
    }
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
    otp_error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// One entry of either array, flattened for the single probe run.
enum Declared<'a> {
    Accepts(&'a ErlTermInput),
    Refuses(&'a ErlTermReject),
}

impl Declared<'_> {
    fn description(&self) -> &str {
        match self {
            Declared::Accepts(i) => &i.description,
            Declared::Refuses(r) => &r.description,
        }
    }

    fn source(&self) -> &str {
        match self {
            Declared::Accepts(i) => &i.source,
            Declared::Refuses(r) => &r.source,
        }
    }
}

/// What the probe reported for one input, before it is checked against the
/// array the input was declared in.
enum ProbeResult {
    Accepted {
        encoded_hex: String,
    },
    Rejected {
        otp_error: OtpError,
        line: u32,
        col: u32,
        reason: String,
    },
}

fn parse_erl_term_line(description: &str, line: &str) -> Result<ProbeResult, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != description {
        return Err(format!(
            "description echo mismatch for {description:?}: got {echo:?}"
        ));
    }
    if let Some(hex) = rest.strip_prefix("ok:") {
        return Ok(ProbeResult::Accepted {
            encoded_hex: hex.to_string(),
        });
    }
    // The probe's two failure prefixes name the reporting module. The
    // `bad_term` third path is a `parse_error` whose reason is exactly the
    // string `erl_parse:parse_term/1` uses when `normalise/1` raises.
    let (scanned, failure) = if let Some(rest) = rest.strip_prefix("parse_error:") {
        (false, rest)
    } else if let Some(rest) = rest.strip_prefix("scan_error:") {
        (true, rest)
    } else {
        return Err(format!(
            "probe output for {description:?} has none of the `ok:` / \
             `parse_error:` / `scan_error:` prefixes: {rest:?}"
        ));
    };
    // `<line>:<col>:<reason>`; the reason itself may contain colons.
    let mut fields = failure.splitn(3, ':');
    let parse_u32 = |what: &str, value: Option<&str>| -> Result<u32, String> {
        value
            .ok_or_else(|| format!("probe failure line for {description:?} has no {what}"))?
            .parse::<u32>()
            .map_err(|e| format!("probe {what} for {description:?} is not a number: {e}"))
    };
    let line = parse_u32("error line", fields.next())?;
    let col = parse_u32("error column", fields.next())?;
    let reason = fields
        .next()
        .ok_or_else(|| format!("probe failure line for {description:?} has no reason"))?
        .to_string();
    let otp_error = if scanned {
        OtpError::Scan
    } else if reason == "bad term" {
        OtpError::BadTerm
    } else {
        OtpError::Syntax
    };
    Ok(ProbeResult::Rejected {
        otp_error,
        line,
        col,
        reason,
    })
}

/// Turn one probe result into an oracle entry, failing if OTP disagreed
/// with the array the input was declared in -- or, for a rejection, with the
/// failure path the entry declared.
fn entry_for(declared: &Declared<'_>, result: ProbeResult) -> Result<ErlTermEntry, String> {
    let description = declared.description().to_string();
    let source = declared.source().to_string();
    match (result, declared) {
        (ProbeResult::Accepted { encoded_hex }, Declared::Accepts(_)) => Ok(ErlTermEntry {
            description,
            source,
            outcome: "ok",
            encoded_hex: Some(encoded_hex),
            error_line: None,
            error_col: None,
            otp_error: None,
            reason: None,
        }),
        (
            ProbeResult::Rejected {
                otp_error,
                line,
                col,
                reason,
            },
            Declared::Refuses(r),
        ) => {
            if otp_error != r.otp_error {
                return Err(format!(
                    "{description:?} declares `otp_error = \"{}\"` but OTP took the \
                     `{}` path (source={source:?}): {line}:{col} {reason}",
                    r.otp_error.as_str(),
                    otp_error.as_str(),
                ));
            }
            Ok(ErlTermEntry {
                description,
                source,
                outcome: "error",
                encoded_hex: None,
                error_line: Some(line),
                error_col: Some(col),
                otp_error: Some(otp_error.as_str()),
                reason: Some(reason),
            })
        }
        (
            ProbeResult::Rejected {
                line, col, reason, ..
            },
            Declared::Accepts(_),
        ) => Err(format!(
            "{description:?} is declared under [[input]] but OTP rejected it \
             (source={source:?}): {line}:{col} {reason}"
        )),
        (ProbeResult::Accepted { .. }, Declared::Refuses(_)) => Err(format!(
            "{description:?} is declared under [[reject]] but OTP accepted it \
             (source={source:?})"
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

    // The declaration rides alongside each input so it survives the
    // flattening of both arrays into one probe run.
    let all: Vec<Declared<'_>> = inputs
        .input
        .iter()
        .map(Declared::Accepts)
        .chain(inputs.reject.iter().map(Declared::Refuses))
        .collect();

    // The probe expects `<description>\t<source>` per line.
    let stdin_lines: Vec<String> = all
        .iter()
        .map(|d| format!("{}\t{}", d.description(), d.source()))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ErlTermEntry> = all
        .iter()
        .zip(&lines)
        .map(|(declared, line)| {
            entry_for(declared, parse_erl_term_line(declared.description(), line)?)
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
         #   otp_error    -- (error) which of parse_term/1's three failure paths\n\
         #                   OTP took: \"syntax\" (yecc refused the tokens),\n\
         #                   \"bad_term\" (yecc parsed it, normalise/1 refused),\n\
         #                   or \"scan\" (erl_scan refused first). Declared per\n\
         #                   entry in inputs.toml and checked against OTP at\n\
         #                   generation, because the path decides whether OTP\n\
         #                   blames the offending token or the start of the\n\
         #                   whole expression\n\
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
    use super::{
        Declared, ErlTermInput, ErlTermReject, OtpError, ProbeResult, entry_for,
        parse_erl_term_line,
    };

    fn input(description: &str, source: &str) -> ErlTermInput {
        ErlTermInput {
            description: description.to_string(),
            source: source.to_string(),
        }
    }

    fn reject(description: &str, source: &str, otp_error: OtpError) -> ErlTermReject {
        ErlTermReject {
            description: description.to_string(),
            source: source.to_string(),
            otp_error,
        }
    }

    #[test]
    fn erl_term_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"42\"\ntypo = 1\n";
        let result: Result<ErlTermInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ErlTermInput must reject unknown field");
    }

    /// `otp_error` belongs to `[[reject]]` only; putting it on an `[[input]]`
    /// entry would read as a declaration that generation never checks.
    #[test]
    fn otp_error_is_an_unknown_field_on_an_accepted_input() {
        let toml = "description = \"t\"\nsource = \"42\"\notp_error = \"scan\"\n";
        let result: Result<ErlTermInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "otp_error must not be accepted on [[input]]"
        );
    }

    #[test]
    fn reject_entry_defaults_to_the_syntax_path() {
        let toml = "description = \"t\"\nsource = \"{a,}\"\n";
        let parsed: ErlTermReject = toml::from_str(toml).unwrap();
        assert_eq!(parsed.otp_error, OtpError::Syntax);
    }

    #[test]
    fn parses_an_accepted_probe_line() {
        match parse_erl_term_line("integer: 42", "integer: 42\tok:836140").unwrap() {
            ProbeResult::Accepted { encoded_hex } => assert_eq!(encoded_hex, "836140"),
            ProbeResult::Rejected { .. } => panic!("expected Accepted"),
        }
    }

    #[test]
    fn parses_a_rejection_whose_reason_contains_colons() {
        let probe = "tuple: trailing comma\tparse_error:1:4:syntax error before: '}'";
        match parse_erl_term_line("tuple: trailing comma", probe).unwrap() {
            ProbeResult::Rejected {
                otp_error,
                line,
                col,
                reason,
            } => {
                assert_eq!(otp_error, OtpError::Syntax);
                assert_eq!((line, col), (1, 4));
                assert_eq!(reason, "syntax error before: '}'");
            }
            ProbeResult::Accepted { .. } => panic!("expected Rejected"),
        }
    }

    #[test]
    fn parses_a_scan_error_the_same_way() {
        let probe = "string: unterminated\tscan_error:1:2:unterminated string";
        assert!(matches!(
            parse_erl_term_line("string: unterminated", probe).unwrap(),
            ProbeResult::Rejected {
                otp_error: OtpError::Scan,
                line: 1,
                col: 2,
                ..
            }
        ));
    }

    /// `bad term` is a `parse_error` on the wire, so the third path is
    /// recognised from the reason text rather than from the prefix.
    #[test]
    fn a_bad_term_reason_classifies_as_the_bad_term_path() {
        let probe = "expression\tparse_error:1:1:bad term";
        assert!(matches!(
            parse_erl_term_line("expression", probe).unwrap(),
            ProbeResult::Rejected {
                otp_error: OtpError::BadTerm,
                ..
            }
        ));
    }

    #[test]
    fn probe_line_without_a_known_prefix_is_an_error() {
        assert!(parse_erl_term_line("t", "t\t836140").is_err());
    }

    #[test]
    fn declaring_an_accepted_source_under_reject_fails_generation() {
        let r = reject("tuple: empty", "{}", OtpError::Syntax);
        let result = entry_for(
            &Declared::Refuses(&r),
            ProbeResult::Accepted {
                encoded_hex: "836800".into(),
            },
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
            &Declared::Accepts(&i),
            ProbeResult::Rejected {
                otp_error: OtpError::Syntax,
                line: 1,
                col: 4,
                reason: "syntax error before: '}'".into(),
            },
        );
        assert!(
            result.is_err(),
            "an [[input]] entry OTP rejects must fail generation"
        );
    }

    /// The class boundary as a gate: an entry filed as a structural syntax
    /// error that OTP now refuses at normalisation instead has moved into a
    /// class where OTP blames the start of the expression, and the Rust
    /// test's position assertion no longer means what it did.
    #[test]
    fn a_rejection_taking_the_wrong_otp_path_fails_generation() {
        let r = reject("expression", "1 + 2", OtpError::Syntax);
        let result = entry_for(
            &Declared::Refuses(&r),
            ProbeResult::Rejected {
                otp_error: OtpError::BadTerm,
                line: 1,
                col: 1,
                reason: "bad term".into(),
            },
        );
        let message = result.err().expect("declared path mismatch must fail");
        assert!(
            message.contains("otp_error") && message.contains("bad_term"),
            "the message must name both the declared and the observed path: {message}"
        );
    }

    #[test]
    fn a_rejection_on_its_declared_path_records_it() {
        let r = reject("integer: illegal digit", "16#g", OtpError::Scan);
        let entry = entry_for(
            &Declared::Refuses(&r),
            ProbeResult::Rejected {
                otp_error: OtpError::Scan,
                line: 1,
                col: 1,
                reason: "illegal integer".into(),
            },
        )
        .expect("declared path matches");
        assert_eq!(entry.otp_error, Some("scan"));
        assert_eq!(entry.outcome, "error");
    }
}
