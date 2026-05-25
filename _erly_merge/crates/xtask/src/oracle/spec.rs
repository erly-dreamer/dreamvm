//! Spec oracle (rizer-spec structural view vs OTP compile + spec/type/callback
//!              attribute extraction)
//!
//! The probe compiles each curated Erlang source module via compile:file/2 with
//! debug_info, extracts the absform list from the Dbgi chunk, and emits:
//!   description\tabsform_etf_hex\tspec_fingerprint
//!
//! The spec_fingerprint is a deterministic structural summary of the
//! spec/type/callback content of the form list, in the format:
//!   "specs:[name/A,...]|types:[kind:name/A,...]|callbacks:[name/A,...]
//!    |exported:[name/A,...]|optional:[name/A,...]"
//!
//! The Rust oracle test decodes absform_etf_hex, runs parse_forms, builds a
//! SpecDb via rizer_spec::from_forms, computes the matching fingerprint,
//! and asserts equality per entry.

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe_blob, write_oracle_file, xtask_dir,
};

const SPEC_PROBE_REL: &str = "oracles/spec/probe.erl";
const SPEC_INPUTS_REL: &str = "oracles/spec/inputs.toml";
const SPEC_ORACLE_REL: &str = "../rizer-spec/tests/fixtures/spec_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct SpecEntry {
    description: String,
    absform_etf_hex: String,
    fingerprint: String,
}

fn parse_spec_line(input: &SpecInput, line: &str) -> Result<SpecEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe line for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    if parts[1].starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?}: {}",
            input.description, parts[1]
        ));
    }
    let absform_etf_hex = parts[1].to_string();
    let fingerprint = parts.get(2).unwrap_or(&"").to_string();
    Ok(SpecEntry {
        description: input.description.clone(),
        absform_etf_hex,
        fingerprint,
    })
}

/// Regenerate the rizer-spec structural oracle by driving
/// `oracles/spec/probe.erl` over the curated Erlang source modules in
/// `oracles/spec/inputs.toml`. Requires OTP on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_spec_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(SPEC_PROBE_REL);
    let output = dir.join(SPEC_ORACLE_REL);

    let inputs: Vec<SpecInput> = load_inputs(&dir.join(SPEC_INPUTS_REL))?;

    let mut blob = String::new();
    for input in &inputs {
        blob.push_str(&input.description);
        blob.push('\n');
        blob.push_str(input.source.trim());
        blob.push('\n');
        blob.push_str("===END===\n");
    }

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe_blob(probe_cmd, &blob, inputs.len())?;

    let entries: Vec<SpecEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_spec_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# spec_oracle.toml -- committed differential oracle for rizer-spec\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-spec-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/spec/probe.erl\n\
         # Inputs:      crates/xtask/oracles/spec/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description     -- human-readable label for the curated source\n\
         #   absform_etf_hex -- hex of term_to_binary(Forms) for the bare form list\n\
         #   fingerprint     -- structural summary of the SpecDb the form list induces:\n\
         #                      \"specs:[name/A,...]|types:[kind:name/A,...]|\n\
         #                       callbacks:[name/A,...]|exported:[name/A,...]|\n\
         #                       optional:[name/A,...]\"\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} spec oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SpecInput;

    #[test]
    fn spec_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"-spec f() -> ok.\"\ntypo = 1\n";
        let result: Result<SpecInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "SpecInput must reject unknown field");
    }
}
