//! Core Erlang oracle (erly-core-erlang)
//!
//! For each curated `.erl` input in `oracles/core-erlang/inputs/`, drives
//! `oracles/core-erlang/probe.erl` (an escript) which compiles each module
//! via `compile:forms/2` with `[to_core, binary, no_copt]` and emits:
//!   - `<name>.cmodule.etf.hex` -- hex-encoded `term_to_binary/1` of the c_module
//!   - `<name>.core.txt`        -- `core_pp:format/1` of the c_module
//!
//! See ADR 0008.

use std::fs;
use std::process::Command;

use super::shared::xtask_dir;

/// Regenerate the erly-core-erlang differential oracle.
pub fn gen_core_erlang_oracle() -> Result<(), String> {
    let xtask = xtask_dir();
    let oracle_dir = xtask.join("oracles/core-erlang");
    let inputs_dir = oracle_dir.join("inputs");
    let outputs_dir = oracle_dir.join("outputs");
    let probe = oracle_dir.join("probe.erl");

    fs::create_dir_all(&outputs_dir).map_err(|e| format!("creating outputs dir: {e}"))?;

    if !probe.exists() {
        return Err(format!("probe not found: {}", probe.display()));
    }

    // Gather input .erl files.
    let mut inputs: Vec<String> = Vec::new();
    for entry in fs::read_dir(&inputs_dir)
        .map_err(|e| format!("reading inputs dir {}: {e}", inputs_dir.display()))?
    {
        let entry = entry.map_err(|e| format!("reading entry: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("erl") {
            let path_str = path
                .to_str()
                .ok_or_else(|| format!("non-UTF-8 input path: {}", path.display()))?;
            inputs.push(path_str.to_string());
        }
    }

    if inputs.is_empty() {
        return Err(format!("no .erl inputs found in {}", inputs_dir.display()));
    }
    inputs.sort();

    // Run the probe for each input.
    for input in &inputs {
        let input_path = std::path::Path::new(input);
        let stem = input_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                format!(
                    "input path has no UTF-8 file stem: {}",
                    input_path.display()
                )
            })?
            .to_string();

        eprintln!("gen-core-erlang-oracle: compiling {stem}...");

        let output = Command::new("escript")
            .arg(probe.as_os_str())
            .arg(input)
            .arg(outputs_dir.as_os_str())
            .output()
            .map_err(|e| format!("running escript for {stem}: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(format!(
                "probe failed for {stem}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            ));
        }

        eprintln!("gen-core-erlang-oracle: {stem} done");
    }

    eprintln!(
        "gen-core-erlang-oracle: {} oracle outputs written to {}",
        inputs.len(),
        outputs_dir.display()
    );
    Ok(())
}
