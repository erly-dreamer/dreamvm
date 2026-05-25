//! Appup fixtures (rizer-appup ETF fixture corpus)
//!
//! The probe calls file:consult/1 on each .appup source file and emits the
//! resulting term as ETF hex. The Rust realfixture test decodes each ETF
//! blob, runs from_term, pretty-prints, and re-parses, asserting structural
//! equality on both round-trip legs.
//!
//! Inputs index a workspace-relative path to each .appup source file.
//! Output goes to crates/rizer-appup/tests/fixtures/ as a TOML oracle file.

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const APPUP_PROBE_REL: &str = "oracles/appup/probe.erl";
const APPUP_INPUTS_REL: &str = "oracles/appup/inputs.toml";
const APPUP_ORACLE_REL: &str = "../rizer-appup/tests/fixtures/appup_fixtures.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppupInput {
    description: String,
    path: String,
}

#[derive(Serialize, Deserialize)]
struct AppupEntry {
    description: String,
    /// Hex-encoded ETF bytes of the appup term from `file:consult/1`.
    etf_hex: String,
}

fn parse_appup_line(input: &AppupInput, line: &str) -> Result<AppupEntry, String> {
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
    Ok(AppupEntry {
        description: input.description.clone(),
        etf_hex: rest.to_string(),
    })
}

/// Regenerate the rizer-appup fixture ETF corpus by driving
/// `oracles/appup/probe.erl` over the curated `.appup` source files in
/// `oracles/appup/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
/// See ADR 0008.
pub fn gen_appup_fixtures() -> Result<(), String> {
    let dir = xtask_dir();
    let workspace_root = dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let probe = dir.join(APPUP_PROBE_REL);
    let output = dir.join(APPUP_ORACLE_REL);

    let inputs: Vec<AppupInput> = load_inputs(&dir.join(APPUP_INPUTS_REL))?;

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

    let entries: Vec<AppupEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_appup_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# appup_fixtures.toml -- ETF fixture corpus for rizer-appup\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-appup-fixtures\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/appup/probe.erl\n\
         # Inputs:      crates/xtask/oracles/appup/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable label for the appup file\n\
         #   etf_hex     -- hex of term_to_binary(Term) for the single top-level term\n\
         #                  from file:consult/1. The term is the 3-tuple\n\
         #                  {{Vsn, Upgrades, Downgrades}} per the appup grammar.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} appup fixture entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::AppupInput;

    #[test]
    fn appup_input_rejects_unknown_field() {
        let toml = "description = \"t\"\npath = \"foo.appup\"\ntypo = 1\n";
        let result: Result<AppupInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "AppupInput must reject unknown field");
    }
}
