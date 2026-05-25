//! Erl-term oracle (rizer-erl-term vs OTP erl_parse:parse_term/1)
//!
//! The probe calls erl_parse:parse_term/1 on each curated Erlang source snippet
//! and emits the resulting term as ETF hex. The Rust oracle test parses the
//! snippet with our parser, encodes the result via rizer_etf::encode_with_prefix,
//! and compares byte-for-byte.
//!
//! Map entries get a structural-equality variant since ETF map encoding key
//! order is non-deterministic (OTP may reorder keys).

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const ERL_TERM_PROBE_REL: &str = "oracles/erl-term/probe.erl";
const ERL_TERM_INPUTS_REL: &str = "oracles/erl-term/inputs.toml";
const ERL_TERM_ORACLE_REL: &str = "../rizer-erl-term/tests/fixtures/erl_term_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErlTermInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct ErlTermEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn parse_erl_term_line(input: &ErlTermInput, line: &str) -> Result<ErlTermEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if rest.starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?} (source={:?}): {rest}",
            input.description, input.source
        ));
    }
    Ok(ErlTermEntry {
        description: input.description.clone(),
        source: input.source.clone(),
        encoded_hex: rest.to_string(),
    })
}

/// Regenerate the rizer-erl-term differential oracle by driving
/// `oracles/erl-term/probe.erl` over the curated Erlang source snippets in
/// `oracles/erl-term/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
/// See ADR 0008.
pub fn gen_erl_term_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERL_TERM_PROBE_REL);
    let output = dir.join(ERL_TERM_ORACLE_REL);

    let inputs: Vec<ErlTermInput> = load_inputs(&dir.join(ERL_TERM_INPUTS_REL))?;

    // The probe expects `<description>\t<source>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| format!("{}\t{}", i.description, i.source))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ErlTermEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_erl_term_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# erl_term_oracle.toml -- committed differential oracle for rizer-erl-term\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-erl-term-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erl-term/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erl-term/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the input case\n\
         #   source       -- Erlang source text fed to erl_parse:parse_term/1\n\
         #   encoded_hex  -- hex of term_to_binary(Term) (includes 131 prefix)\n\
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

/// Regenerate the rizer-release test fixture tarballs.
///
/// At v0.1 this invokes `cargo build -p rizer-release` after deleting the
/// existing fixture files so that `build.rs` regenerates them. No OTP
/// required. See `crates/rizer-release/tests/fixtures/README.md`.
pub fn gen_release_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join("crates/rizer-release/tests/fixtures");

    // Delete existing fixture tarballs so build.rs regenerates them.
    for name in &["minimal_release.tar", "comprehensive_release.tar.gz"] {
        let path = fixtures_dir.join(name);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("removing {}: {e}", path.display()))?;
            eprintln!("removed {}", path.display());
        }
    }

    // Trigger a build of rizer-release; build.rs will regenerate the fixtures.
    let status = std::process::Command::new("cargo")
        .args(["build", "-p", "rizer-release"])
        .current_dir(&workspace_root)
        .status()
        .map_err(|e| format!("spawning cargo build: {e}"))?;

    if !status.success() {
        return Err(format!(
            "cargo build -p rizer-release failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("release fixtures regenerated in {}", fixtures_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ErlTermInput;

    #[test]
    fn erl_term_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"42\"\ntypo = 1\n";
        let result: Result<ErlTermInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ErlTermInput must reject unknown field");
    }
}
