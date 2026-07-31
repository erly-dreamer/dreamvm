//! BeamFormat oracle (erly-beam-format structural decoders vs beam_lib)

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const BEAM_FORMAT_PROBE_REL: &str = "oracles/beam-format/probe.erl";
const BEAM_FORMAT_INPUTS_REL: &str = "oracles/beam-format/inputs.toml";
const BEAM_FORMAT_ORACLE_REL: &str = "../erly-beam-format/tests/fixtures/beam_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BeamFormatInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct BeamFormatEntry {
    description: String,
    path: String,
    digest_hex: String,
}

pub fn gen_beam_format_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    // Workspace root is one level above the xtask crate directory.
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(BEAM_FORMAT_PROBE_REL);
    let output = dir.join(BEAM_FORMAT_ORACLE_REL);

    let inputs: Vec<BeamFormatInput> = load_inputs(&dir.join(BEAM_FORMAT_INPUTS_REL))?;

    // The probe expects absolute paths, one per stdin line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            workspace_root
                .join(&i.path)
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 path for {:?}", i.description))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<BeamFormatEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, digest_hex)| BeamFormatEntry {
            description: input.description.clone(),
            path: input.path.clone(),
            digest_hex: digest_hex.clone(),
        })
        .collect();

    let header = format!(
        "# beam_oracle.toml -- committed differential oracle for erly-beam-format\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-beam-format-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/beam-format/probe.erl\n\
         # Inputs:      crates/xtask/oracles/beam-format/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the fixture\n\
         #   path        -- workspace-relative path to the .beam fixture\n\
         #   digest_hex  -- hex-encoded ETF from beam_lib:chunks/2 structural digest\n",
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
    use super::BeamFormatInput;

    #[test]
    fn beam_format_input_rejects_unknown_field() {
        let toml = "description = \"t\"\npath = \"a.beam\"\ntypo_field = true\n";
        let result: Result<BeamFormatInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "BeamFormatInput must reject unknown field");
    }
}
