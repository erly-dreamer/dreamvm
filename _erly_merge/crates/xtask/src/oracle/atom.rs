//! Atom oracle (erly-symbols::Atom vs OTP binary_to_atom/2)

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const ATOM_PROBE_REL: &str = "oracles/atom/probe.erl";
const ATOM_INPUTS_REL: &str = "oracles/atom/inputs.toml";
const ATOM_ORACLE_REL: &str = "../erly-symbols/tests/fixtures/atom_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AtomInput {
    description: String,
    encoding: String,
    hex_input: Option<String>,
    repeat_unit: Option<String>,
    repeat_count: Option<usize>,
}

impl AtomInput {
    fn hex_bytes(&self) -> Result<String, String> {
        match (&self.hex_input, &self.repeat_unit, self.repeat_count) {
            (Some(direct), None, None) => Ok(direct.to_uppercase()),
            (None, Some(unit), Some(n)) => Ok(unit.to_uppercase().repeat(n)),
            _ => Err(format!(
                "input {:?}: must declare either `hex_input` or `repeat_unit + repeat_count`",
                self.description
            )),
        }
    }
}

#[derive(Serialize)]
struct AtomEntry {
    description: String,
    input_hex: String,
    encoding: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn parse_atom_line(input: &AtomInput, hex: &str, line: &str) -> Result<AtomEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() != 3 {
        return Err(format!("malformed probe line: {line:?}"));
    }
    if parts[0] != hex || parts[1] != input.encoding {
        return Err(format!(
            "probe output mismatch for {:?}: got {}/{}, expected {hex}/{}",
            input.description, parts[0], parts[1], input.encoding,
        ));
    }
    let (outcome, output_hex, reason) = if let Some(h) = parts[2].strip_prefix("ok:") {
        ("ok", Some(h.to_string()), None)
    } else if let Some(r) = parts[2].strip_prefix("error:") {
        ("error", None, Some(r.to_string()))
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {:?}",
            parts[2]
        ));
    };
    Ok(AtomEntry {
        description: input.description.clone(),
        input_hex: hex.to_string(),
        encoding: input.encoding.clone(),
        outcome,
        output_hex,
        reason,
    })
}

pub fn gen_atom_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ATOM_PROBE_REL);
    let output = dir.join(ATOM_ORACLE_REL);

    let inputs: Vec<AtomInput> = load_inputs(&dir.join(ATOM_INPUTS_REL))?;
    let hexes: Vec<String> = inputs
        .iter()
        .map(|i| i.hex_bytes())
        .collect::<Result<_, _>>()?;
    let stdin_lines: Vec<String> = inputs
        .iter()
        .zip(&hexes)
        .map(|(i, h)| format!("{h}\t{}", i.encoding))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let mut entries: Vec<AtomEntry> = inputs
        .iter()
        .zip(&hexes)
        .zip(&lines)
        .map(|((input, hex), line)| parse_atom_line(input, hex, line))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# atom_oracle.toml -- committed differential oracle for erly_symbols::Atom\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-atom-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/atom/probe.erl\n\
         # Inputs:      crates/xtask/oracles/atom/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the input case\n\
         #   input_hex   -- raw bytes fed to binary_to_atom/2, hex-encoded\n\
         #   encoding    -- \"utf8\" or \"latin1\"\n\
         #   outcome     -- \"ok\" or \"error\"\n\
         #   output_hex  -- (ok) atom_to_binary(atom, utf8), hex-encoded\n\
         #   reason      -- (error) the error class: badarg | system_limit\n",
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
    use super::AtomInput;

    #[test]
    fn atom_input_rejects_unknown_field() {
        // A typo'd field name (e.g. `hex_inpt` instead of `hex_input`) must
        // produce a deserialization error rather than silently dropping data.
        let toml = "description = \"test\"\nencoding = \"utf8\"\nhex_inpt = \"DEADBEEF\"\n";
        let result: Result<AtomInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "AtomInput must reject unknown field hex_inpt"
        );
    }
}
