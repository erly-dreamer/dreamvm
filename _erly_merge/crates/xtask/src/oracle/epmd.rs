//! EPMD oracle (rizer-epmd encoders/decoders vs real OTP epmd daemon)
//!
//! The probe starts a real epmd on a non-default port (14369) per scenario,
//! executes the operation, captures the exact bytes exchanged, then kills the
//! daemon. The xtask serialises the curated inputs to TSV and passes them to
//! the probe; each output line is <description>\t<req_hex>\t<resp_hex>.
//!
//! TSV format consumed by probe.erl:
//!   <desc>\top=<op>\t<key=value>...\tpreregister:<name>:<port>,...
//! where the preregister token is always the last token and "preregister:"
//! (no nodes) encodes an empty preregister list.

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const EPMD_PROBE_REL: &str = "oracles/epmd/probe.erl";
const EPMD_INPUTS_REL: &str = "oracles/epmd/inputs.toml";
const EPMD_ORACLE_REL: &str = "../rizer-epmd/tests/fixtures/epmd_oracle.toml";

/// One pre-registration entry: a node to register before the main operation.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct EpmdPreregEntry {
    name: String,
    port: u16,
}

/// One curated EPMD scenario from inputs.toml.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EpmdInput {
    description: String,
    op: String,
    // register fields
    name: Option<String>,
    port: Option<u16>,
    node_type: Option<String>,
    highest_version: Option<u16>,
    lowest_version: Option<u16>,
    extra_hex: Option<String>,
    // port_please field
    target: Option<String>,
    // shared
    #[serde(default)]
    preregister: Vec<EpmdPreregEntry>,
}

/// One entry in the committed oracle file.
#[derive(Serialize, Deserialize)]
struct EpmdEntry {
    description: String,
    req_hex: String,
    resp_hex: String,
}

/// Serialise an `EpmdInput` to the TSV line format consumed by probe.erl.
///
/// Format: `<desc>\top=<op>\t<key=val>...\tpreregister:<name>:<port>,...`
fn epmd_input_to_tsv(input: &EpmdInput) -> String {
    let mut tokens: Vec<String> = Vec::new();
    tokens.push(input.description.clone());
    tokens.push(format!("op={}", input.op));

    match input.op.as_str() {
        "register" => {
            let name = input.name.as_deref().unwrap_or("");
            let port = input.port.unwrap_or(0);
            let node_type = input.node_type.as_deref().unwrap_or("Normal");
            let hi = input.highest_version.unwrap_or(6);
            let lo = input.lowest_version.unwrap_or(6);
            let extra = input.extra_hex.as_deref().unwrap_or("");
            tokens.push(format!("name={name}"));
            tokens.push(format!("port={port}"));
            tokens.push(format!("node_type={node_type}"));
            tokens.push(format!("highest_version={hi}"));
            tokens.push(format!("lowest_version={lo}"));
            tokens.push(format!("extra_hex={extra}"));
        }
        "port_please" => {
            let target = input.target.as_deref().unwrap_or("");
            tokens.push(format!("target={target}"));
        }
        "names" | "kill" => {
            // No additional params.
        }
        other => {
            // Should not happen with a valid inputs.toml, but surface it.
            tokens.push(format!("unknown_op={other}"));
        }
    }

    // Preregister token: always present as the last token.
    let prereg: String = input
        .preregister
        .iter()
        .map(|e| format!("{}:{}", e.name, e.port))
        .collect::<Vec<_>>()
        .join(",");
    tokens.push(format!("preregister:{prereg}"));

    tokens.join("\t")
}

/// Parse one probe output line into an `EpmdEntry`.
///
/// Expected format: `<description>\t<req_hex>\t<resp_hex>`
fn parse_epmd_line(input: &EpmdInput, line: &str) -> Result<EpmdEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe output line for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    let req_hex = parts[1].to_string();
    let resp_hex = parts.get(2).map(|s| s.to_string()).unwrap_or_default();

    Ok(EpmdEntry {
        description: input.description.clone(),
        req_hex,
        resp_hex,
    })
}

/// Regenerate the rizer-epmd differential oracle by driving
/// `oracles/epmd/probe.erl` against a real EPMD daemon on a non-default
/// port. Requires OTP (`escript`, `epmd`) on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_epmd_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(EPMD_PROBE_REL);
    let output = dir.join(EPMD_ORACLE_REL);

    let inputs: Vec<EpmdInput> = load_inputs(&dir.join(EPMD_INPUTS_REL))?;

    let stdin_lines: Vec<String> = inputs.iter().map(epmd_input_to_tsv).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<EpmdEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_epmd_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# epmd_oracle.toml -- committed differential oracle for rizer-epmd\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-epmd-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/epmd/probe.erl\n\
         # Inputs:      crates/xtask/oracles/epmd/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- human-readable scenario label\n\
         #   req_hex     -- hex-encoded bytes of the complete request frame\n\
         #                  (2-byte length prefix + tag + body, as written to wire)\n\
         #   resp_hex    -- hex-encoded bytes of the daemon's response\n\
         #\n\
         # Reproducibility caveat: the `creation` field in ALIVE2_X_RESP\n\
         # responses (register_*) is nondeterministic per fresh daemon, so\n\
         # the trailing 4 bytes of those resp_hex values drift across regens.\n\
         # The Rust oracle test asserts structural fields (accepted, raw_result)\n\
         # rather than byte-equality on resp_hex for register entries; all\n\
         # other entries are byte-stable.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} epmd oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{EpmdInput, EpmdPreregEntry};

    #[test]
    fn epmd_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nop = \"register\"\ntypo_field = 1\n";
        let result: Result<EpmdInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "EpmdInput must reject unknown field");
    }

    #[test]
    fn epmd_prereg_entry_rejects_unknown_field() {
        // EpmdPreregEntry is deserialized inline via serde; confirm deny_unknown_fields
        // is active on the nested struct as well.
        let toml = "name = \"foo\"\nport = 4369\ntypo = true\n";
        let result: Result<EpmdPreregEntry, _> = toml::from_str(toml);
        assert!(result.is_err(), "EpmdPreregEntry must reject unknown field");
    }
}
