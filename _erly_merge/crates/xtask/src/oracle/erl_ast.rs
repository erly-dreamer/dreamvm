//! Erl-AST oracle (erly-erl-ast::parse_forms vs OTP compile + beam_lib)
//!
//! The probe compiles each curated Erlang source module via compile:file/2
//! with debug_info, extracts the absform list from the Dbgi chunk, and emits:
//!   description\tabsform_etf_hex\tfingerprint
//!
//! The Rust oracle test decodes absform_etf_hex, runs parse_forms, computes
//! a matching fingerprint, and asserts equality per entry.

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe_blob,
    write_oracle_file, xtask_dir,
};

const ERL_AST_PROBE_REL: &str = "oracles/erl-ast/probe.erl";
const ERL_AST_INPUTS_REL: &str = "oracles/erl-ast/inputs.toml";
const ERL_AST_ORACLE_REL: &str = "../erly-erl-ast/tests/fixtures/erl_ast_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErlAstInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct ErlAstEntry {
    description: String,
    absform_etf_hex: String,
    fingerprint: String,
}

fn parse_erl_ast_line(input: &ErlAstInput, line: &str) -> Result<ErlAstEntry, String> {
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
    Ok(ErlAstEntry {
        description: input.description.clone(),
        absform_etf_hex,
        fingerprint,
    })
}

pub fn gen_erl_ast_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERL_AST_PROBE_REL);
    let output = dir.join(ERL_AST_ORACLE_REL);

    let inputs: Vec<ErlAstInput> = load_inputs(&dir.join(ERL_AST_INPUTS_REL))?;

    // Build the multi-line stdin blob. Each block: description line, source
    // lines, sentinel ===END===. The probe emits one output line per block.
    let mut blob = String::new();
    for input in &inputs {
        blob.push_str(&input.description);
        blob.push('\n');
        blob.push_str(input.source.trim());
        blob.push('\n');
        blob.push_str("===END===\n");
    }

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe_blob(probe_cmd, &blob, inputs.len())?;

    let entries: Vec<ErlAstEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_erl_ast_line(input, line))
        .collect::<Result<_, _>>()?;
    // Preserve input order so entries match the curated progression.

    let header = format!(
        "# erl_ast_oracle.toml -- committed differential oracle for erly-erl-ast\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   mise exec -- cargo xtask gen-erl-ast-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erl-ast/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erl-ast/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description     -- human-readable label for the curated source\n\
         #   absform_etf_hex -- hex of term_to_binary(Forms) for the bare\n\
         #                      form list (without the raw_abstract_v1\n\
         #                      wrapper beam_lib adds)\n\
         #   fingerprint     -- structural summary:\n\
         #                      module:M|exports:N|functions:[f/A,...]|forms:[tag,...]\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} erl-ast oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ErlAstInput;

    #[test]
    fn erl_ast_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"f() -> ok.\"\ntypo = 1\n";
        let result: Result<ErlAstInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ErlAstInput must reject unknown field");
    }
}
