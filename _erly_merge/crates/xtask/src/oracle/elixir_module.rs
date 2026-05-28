//! Elixir-module oracle (erly-symbols cross-language conversions vs
//! Elixir Module.concat)

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, render_body, run_probe, verify_elixir_version, write_oracle_file, xtask_dir,
};

const ELIXIR_PROBE_REL: &str = "oracles/elixir-module/probe.exs";
const ELIXIR_INPUTS_REL: &str = "oracles/elixir-module/inputs.toml";
const ELIXIR_ORACLE_REL: &str = "../erly-symbols/tests/fixtures/elixir_module_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElixirInput {
    description: String,
    module: String,
}

#[derive(Serialize)]
struct ElixirEntry {
    description: String,
    module: String,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_atom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn parse_elixir_line(input: &ElixirInput, line: &str) -> Result<ElixirEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.module {
        return Err(format!(
            "probe output mismatch for {:?}: got input echo {echo:?}, expected {:?}",
            input.description, input.module
        ));
    }
    let (outcome, beam_atom, reason) = if let Some(a) = rest.strip_prefix("ok:") {
        ("ok", Some(a.to_string()), None)
    } else if let Some(r) = rest.strip_prefix("error:") {
        ("error", None, Some(r.to_string()))
    } else {
        return Err(format!(
            "expected `ok:` or `error:` prefix in {rest:?} for {:?}",
            input.description
        ));
    };
    Ok(ElixirEntry {
        description: input.description.clone(),
        module: input.module.clone(),
        outcome,
        beam_atom,
        reason,
    })
}

pub fn gen_elixir_module_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ELIXIR_PROBE_REL);
    let output = dir.join(ELIXIR_ORACLE_REL);

    let inputs: Vec<ElixirInput> = load_inputs(&dir.join(ELIXIR_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(|i| i.module.clone()).collect();

    let elixir_ver = verify_elixir_version()?;

    let mut probe_cmd = Command::new("elixir");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let mut entries: Vec<ElixirEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_elixir_line(input, line))
        .collect::<Result<_, _>>()?;
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# elixir_module_oracle.toml -- committed differential oracle for\n\
         # erly_symbols Elixir-module conversions.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   mise exec -- cargo xtask gen-elixir-module-oracle\n\
         #\n\
         # {elixir_ver}\n\
         # Probe:   crates/xtask/oracles/elixir-module/probe.exs\n\
         # Inputs:  crates/xtask/oracles/elixir-module/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the input case\n\
         #   module      -- dotted Elixir module name as written in source\n\
         #   outcome     -- \"ok\" or \"error\"\n\
         #   beam_atom   -- (ok) the canonical BEAM atom string from Atom.to_string(Module.concat(parts))\n\
         #   reason      -- (error) the exception message from Module.concat\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} oracle entries to {} ({elixir_ver})",
        count,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ElixirInput;

    #[test]
    fn elixir_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nmodule = \"Foo\"\ntypo = 1\n";
        let result: Result<ElixirInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ElixirInput must reject unknown field");
    }
}
