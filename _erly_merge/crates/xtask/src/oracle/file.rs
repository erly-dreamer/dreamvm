//! `file` oracle for `erly-file` reply decoders.
//!
//! The pinned-OTP probe creates an isolated temporary tree and captures
//! replies for whole-file reads, directory listing, file and link metadata,
//! write options, links, and the shared mutation result shape. It
//! canonicalizes host-specific metadata and unspecified directory order
//! after OTP produces each reply.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/file/probe.erl";
const INPUTS_REL: &str = "oracles/file/inputs.toml";
const ORACLE_REL: &str = "../erly-file/tests/fixtures/file_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileInput {
    description: String,
    scenario: String,
}

#[derive(Serialize, Deserialize)]
struct FileEntry {
    description: String,
    scenario: String,
    reply_hex: String,
}

fn input_to_tsv(input: &FileInput) -> String {
    format!("{}\t{}", input.description, input.scenario)
}

fn parse_line(input: &FileInput, line: &str) -> Result<FileEntry, String> {
    let parts: Vec<&str> = line.splitn(2, '\t').collect();
    if parts.len() != 2 {
        return Err(format!(
            "malformed file probe output for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    Ok(FileEntry {
        description: input.description.clone(),
        scenario: input.scenario.clone(),
        reply_hex: parts[1].to_owned(),
    })
}

/// Regenerate the committed `erly-file` differential oracle.
pub fn gen_file_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let inputs: Vec<FileInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();
    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut command = mise_exec(&vsn, "escript");
    command.arg(dir.join(PROBE_REL));
    let lines = run_probe(command, &stdin_lines)?;
    let entries: Vec<FileEntry> = inputs
        .iter()
        .zip(lines)
        .map(|(input, line)| parse_line(input, &line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# file_oracle.toml - committed differential oracle for erly-file\n\
         # reply decoders.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-file-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/file/probe.erl\n\
         # Inputs:  crates/xtask/oracles/file/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description - scenario label\n\
         #   scenario    - probe scenario type\n\
         #   reply_hex   - term_to_binary hex of the canonical OTP reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    let output = dir.join(ORACLE_REL);
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} file oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::FileInput;

    #[test]
    fn file_input_rejects_unknown_field() {
        let input = "description = \"test\"\nscenario = \"read_file\"\ntypo = 1\n";
        let result: Result<FileInput, _> = toml::from_str(input);
        assert!(result.is_err());
    }
}
