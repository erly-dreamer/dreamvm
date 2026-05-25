//! Relup fixtures (rizer-relup ETF fixture corpus)
//!
//! The probe calls file:consult/1 on each .relup source file and emits the
//! resulting term as ETF hex. The Rust realfixture test decodes each ETF
//! blob and calls from_term, asserting success and ASCII print output.
//!
//! Inputs index a workspace-relative path to each .relup source file.
//! Output goes to crates/rizer-relup/tests/fixtures/ as a TOML oracle file.

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const RELUP_PROBE_REL: &str = "oracles/relup/probe.erl";
const RELUP_INPUTS_REL: &str = "oracles/relup/inputs.toml";
const RELUP_ORACLE_REL: &str = "../rizer-relup/tests/fixtures/relup_fixtures.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelupInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct RelupEntry {
    description: String,
    /// Hex-encoded ETF bytes of the relup term from `file:consult/1`.
    etf_hex: String,
}

fn parse_relup_line(input: &RelupInput, line: &str) -> Result<RelupEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if let Some(err) = rest.strip_prefix("error:") {
        return Err(format!(
            "probe returned error for {:?}: {err}",
            input.description
        ));
    }
    Ok(RelupEntry {
        description: input.description.clone(),
        etf_hex: rest.to_string(),
    })
}

/// Regenerate the rizer-relup fixture ETF corpus by driving
/// `oracles/relup/probe.erl` over the curated `.relup` source files in
/// `oracles/relup/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
/// See ADR 0008.
pub fn gen_relup_fixtures() -> Result<(), String> {
    let dir = xtask_dir();
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(RELUP_PROBE_REL);
    let output = dir.join(RELUP_ORACLE_REL);

    let inputs: Vec<RelupInput> = load_inputs(&dir.join(RELUP_INPUTS_REL))?;

    // The probe expects `<description>\t<absolute-path>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            let abs = workspace_root.join(&i.path);
            let abs_str = abs
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path for {:?}", i.description))?;
            Ok(format!("{}\t{abs_str}", i.description))
        })
        .collect::<Result<_, String>>()?;

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<RelupEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_relup_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# relup_fixtures.toml -- ETF fixture corpus for rizer-relup\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-relup-fixtures\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/relup/probe.erl\n\
         # Inputs:      crates/xtask/oracles/relup/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the relup file\n\
         #   etf_hex     -- hex of term_to_binary(Term) for the single top-level term\n\
         #                  from file:consult/1. The term is the 3-tuple\n\
         #                  {{Vsn, [{{UpFromVsn, Descr, Instructions}}],\n\
         #                         [{{DownToVsn, Descr, Instructions}}]}}\n\
         #                  per the relup grammar.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} relup fixture entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::RelupInput;

    #[test]
    fn relup_input_rejects_unknown_field() {
        let toml = "description = \"t\"\npath = \"foo.relup\"\ntypo = 1\n";
        let result: Result<RelupInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "RelupInput must reject unknown field");
    }
}
