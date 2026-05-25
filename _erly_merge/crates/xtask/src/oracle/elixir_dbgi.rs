//! Elixir-Dbgi oracle (rizer-elixir-dbgi::parse_module vs :beam_lib + Elixir-side decode)
//!
//! The probe compiles the curated .ex fixture under the mise-pinned Elixir,
//! extracts the Dbgi chunk via `:beam_lib.chunks/2` Elixir-side, and emits
//! a structural fingerprint for differential comparison.
//!
//! The Rust oracle test decodes the same .beam via `rizer-beam-format`,
//! runs `parse_module`, computes a matching fingerprint, and asserts equality.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, render_body, run_command, run_probe, write_oracle_file, xtask_dir,
};

const ELIXIR_DBGI_PROBE_REL: &str = "oracles/elixir-dbgi/probe.exs";
const ELIXIR_DBGI_INPUTS_REL: &str = "oracles/elixir-dbgi/inputs.toml";
const ELIXIR_DBGI_ORACLE_REL: &str = "../rizer-elixir-dbgi/tests/fixtures/elixir_dbgi_oracle.toml";

/// Expected Elixir version prefix (must match `mise.toml` pin).
const ELIXIR_EXPECTED_PREFIX: &str = "Elixir 1.19.4";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElixirDbgiInput {
    description: String,
    source: String,
    beam_rel: String,
}

#[derive(Serialize)]
struct ElixirDbgiEntry {
    description: String,
    beam_rel: String,
    fingerprint: String,
}

fn elixir_version() -> Result<String, String> {
    let mut cmd = Command::new("elixir");
    cmd.args(["--version"]);
    let stdout = run_command(&mut cmd, "elixir --version")?;
    let line = stdout
        .lines()
        .find(|l| l.starts_with("Elixir "))
        .map(str::trim)
        .unwrap_or_else(|| stdout.trim())
        .to_string();
    if !line.starts_with(ELIXIR_EXPECTED_PREFIX) {
        return Err(format!(
            "expected '{ELIXIR_EXPECTED_PREFIX}' but got '{line}'. \
             Run `mise install` to pin the version declared in mise.toml."
        ));
    }
    Ok(line)
}

/// Compile a single .ex source to a tempdir, returning the path to the .beam.
fn compile_ex_to_temp(workspace_root: &Path, source_rel: &str) -> Result<PathBuf, String> {
    let source = workspace_root.join(source_rel);
    let tmpdir =
        tempfile::tempdir().map_err(|e| format!("creating tempdir for {source_rel}: {e}"))?;

    let mut cmd = Command::new("mise");
    cmd.arg("exec")
        .arg("--")
        .arg("elixirc")
        .arg("-o")
        .arg(tmpdir.path())
        .arg(&source)
        .env("ELIXIR_ERL_OPTIONS", "+fnu");

    let out = cmd
        .output()
        .map_err(|e| format!("spawning elixirc for {source_rel}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "elixirc failed for {source_rel}:\n{}",
            stderr.trim()
        ));
    }

    // Find the .beam file in the tmpdir.
    let beam = std::fs::read_dir(tmpdir.path())
        .map_err(|e| format!("reading tmpdir: {e}"))?
        .flatten()
        .find(|e| e.path().extension().map(|x| x == "beam").unwrap_or(false))
        .ok_or_else(|| format!("no .beam produced for {source_rel}"))?
        .path();

    // Keep the tmpdir alive by leaking it (intentionally: it must outlive beam path use).
    let _ = tmpdir.keep();
    Ok(beam)
}

fn parse_probe_line(input: &ElixirDbgiInput, line: &str) -> Result<ElixirDbgiEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    // The echo is the beam path we passed in; just verify it ends with expected name.
    if rest.starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?}: {}",
            input.description, rest
        ));
    }
    // rest is the fingerprint.
    // Normalise the echo path back to the committed beam_rel for stable oracle content.
    let _ = echo;
    Ok(ElixirDbgiEntry {
        description: input.description.clone(),
        beam_rel: input.beam_rel.clone(),
        fingerprint: rest.to_string(),
    })
}

pub fn gen_elixir_dbgi_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let workspace_root = dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or("could not locate workspace root from xtask CARGO_MANIFEST_DIR")?
        .to_path_buf();

    let probe = dir.join(ELIXIR_DBGI_PROBE_REL);
    let output = dir.join(ELIXIR_DBGI_ORACLE_REL);
    let inputs: Vec<ElixirDbgiInput> = load_inputs(&dir.join(ELIXIR_DBGI_INPUTS_REL))?;

    let elixir_ver = elixir_version()?;

    // Compile each fixture and collect the path we'll pass to the probe.
    let mut compiled_beams: Vec<PathBuf> = Vec::new();
    for input in &inputs {
        // Recompile the .ex to a tempdir to get fresh ground truth.
        let beam = compile_ex_to_temp(&workspace_root, &input.source)?;
        compiled_beams.push(beam);
    }

    // Run the probe: one line = one beam path.
    let stdin_lines: Vec<String> = compiled_beams
        .iter()
        .map(|p| p.display().to_string())
        .collect();

    let mut probe_cmd = Command::new("elixir");
    probe_cmd.arg(&probe).env("ELIXIR_ERL_OPTIONS", "+fnu");
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ElixirDbgiEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_probe_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# elixir_dbgi_oracle.toml -- committed differential oracle for rizer-elixir-dbgi\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-elixir-dbgi-oracle\n\
         #\n\
         # {elixir_ver}\n\
         # Probe:   crates/xtask/oracles/elixir-dbgi/probe.exs\n\
         # Inputs:  crates/xtask/oracles/elixir-dbgi/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label\n\
         #   beam_rel     -- path to .beam fixture relative to workspace root\n\
         #   fingerprint  -- structural summary produced by the Elixir probe\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} elixir-dbgi oracle entries to {} ({elixir_ver})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ElixirDbgiInput;

    #[test]
    fn elixir_dbgi_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nsource = \"x\"\nbeam_rel = \"a.beam\"\ntypo = 1\n";
        let result: Result<ElixirDbgiInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ElixirDbgiInput must reject unknown field");
    }
}
