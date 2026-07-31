//! BeamDisasm oracle (erly-beam-disasm vs beam_disasm:file/1).

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const BEAM_DISASM_PROBE_REL: &str = "oracles/beam-disasm/probe.erl";
const BEAM_DISASM_INPUTS_REL: &str = "oracles/beam-disasm/inputs.toml";
const BEAM_DISASM_ORACLE_REL: &str = "../erly-beam-disasm/tests/fixtures/beam_disasm_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BeamDisasmInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct BeamDisasmEntry {
    description: String,
    path: String,
    /// Hex-encoded `term_to_binary(beam_disasm:file(Bytes))`.
    disasm_hex: String,
}

pub fn gen_beam_disasm_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    // Workspace root is one level above the xtask crate directory.
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(BEAM_DISASM_PROBE_REL);
    let output = dir.join(BEAM_DISASM_ORACLE_REL);

    let inputs: Vec<BeamDisasmInput> = load_inputs(&dir.join(BEAM_DISASM_INPUTS_REL))?;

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

    let entries: Vec<BeamDisasmEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, disasm_hex)| BeamDisasmEntry {
            description: input.description.clone(),
            path: input.path.clone(),
            disasm_hex: disasm_hex.clone(),
        })
        .collect();

    let header = format!(
        "# beam_disasm_oracle.toml -- committed differential oracle for erly-beam-disasm\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-beam-disasm-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/beam-disasm/probe.erl\n\
         # Inputs:      crates/xtask/oracles/beam-disasm/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the fixture\n\
         #   path        -- workspace-relative path to the .beam fixture\n\
         #   disasm_hex  -- hex-encoded term_to_binary(beam_disasm:file(Bytes))\n",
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
    use super::BeamDisasmInput;

    #[test]
    fn beam_disasm_input_rejects_unknown_field() {
        let toml = "description = \"t\"\npath = \"foo.beam\"\ntypo = 1\n";
        let result: Result<BeamDisasmInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "BeamDisasmInput must reject unknown field");
    }
}
