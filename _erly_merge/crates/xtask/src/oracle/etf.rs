//! ETF oracle (erly-etf vs OTP term_to_binary/1)

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const ETF_PROBE_REL: &str = "oracles/etf/probe.erl";
const ETF_INPUTS_REL: &str = "oracles/etf/inputs.toml";
const ETF_ORACLE_REL: &str = "../erly-etf/tests/fixtures/etf_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EtfInput {
    description: String,
    source: String,
}

#[derive(Serialize)]
struct EtfEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn parse_etf_line(input: &EtfInput, line: &str) -> Result<EtfEntry, String> {
    let (echo, encoded_hex) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.source {
        return Err(format!(
            "probe output mismatch for {:?}: got source echo {echo:?}, expected {:?}",
            input.description, input.source
        ));
    }
    if encoded_hex.starts_with("scan_error:") || encoded_hex.starts_with("parse_error:") {
        return Err(format!(
            "probe returned error for {:?} ({:?}): {encoded_hex}",
            input.description, input.source
        ));
    }
    Ok(EtfEntry {
        description: input.description.clone(),
        source: input.source.clone(),
        encoded_hex: encoded_hex.to_string(),
    })
}

pub fn gen_etf_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ETF_PROBE_REL);
    let output = dir.join(ETF_ORACLE_REL);

    let inputs: Vec<EtfInput> = load_inputs(&dir.join(ETF_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(|i| i.source.clone()).collect();

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EtfEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_etf_line(input, line))
        .collect::<Result<_, _>>()?;
    // Note: ETF oracle preserves input order (no sort) so entries
    // line up with the curated input progression in inputs.toml.

    let header = format!(
        "# etf_oracle.toml -- committed differential oracle for erly-etf\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-etf-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/etf/probe.erl\n\
         # Inputs:      crates/xtask/oracles/etf/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the term being encoded\n\
         #   source       -- Erlang source text fed to erl_scan + erl_parse + term_to_binary/1\n\
         #   encoded_hex  -- hex-encoded bytes from term_to_binary/1 (includes 131 prefix)\n\
         #\n\
         # NOTE: Pid, Port, and Reference are absent because they involve\n\
         # runtime state not expressible in stable source. Native records use\n\
         # records:create/4 expressions in the input file. Runtime-state terms\n\
         # are covered by decode unit tests and round-trip property tests.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::EtfInput;

    #[test]
    fn etf_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"42\"\ntypo = 1\n";
        let result: Result<EtfInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "EtfInput must reject unknown field");
    }
}
