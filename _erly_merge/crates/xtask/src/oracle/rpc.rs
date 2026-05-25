//! RPC oracle (rizer-rpc gen_call / gen_cast wire shapes vs real OTP
//!             rpc:call / rpc:cast byte streams captured from the wire)
//!
//! The probe acts as a TCP acceptor, runs the OTP distribution handshake
//! against real OTP `erl` subprocesses (reusing the erldist probe's
//! machinery), and after the handshake captures the single post-handshake
//! dist frame (the REG_SEND carrying the gen_call or gen_cast envelope
//! directed at the rex registered name).
//!
//! The Rust oracle test drives our Handshake::accept state machine over the
//! wire_from_peer_hex bytes, converts into a Connection, and feeds the
//! residual post-handshake bytes through it, asserting that the decoded
//! DistMessage::RegSend has to_name == "rex" and the expected envelope shape.

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const RPC_PROBE_REL: &str = "oracles/rpc/probe.erl";
const RPC_INPUTS_REL: &str = "oracles/rpc/inputs.toml";
const RPC_ORACLE_REL: &str = "../rizer-rpc/tests/fixtures/rpc_oracle.toml";

/// One curated RPC input scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcInput {
    description: String,
    scenario_op: String,
    module: String,
    function: String,
    args: String,
    cookie: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct RpcEntry {
    /// Human-readable scenario label.
    description: String,
    /// Hex-encoded bytes the probe (acceptor) sent to OTP.
    wire_to_peer_hex: String,
    /// Hex-encoded bytes the OTP node (initiator) sent to the probe.
    wire_from_peer_hex: String,
}

/// Convert an `RpcInput` to the TSV line sent to the probe on stdin.
fn rpc_input_to_tsv(input: &RpcInput) -> String {
    [
        input.description.clone(),
        format!("scenario_op={}", input.scenario_op),
        format!("module={}", input.module),
        format!("function={}", input.function),
        format!("args={}", input.args),
        format!("cookie={}", input.cookie),
    ]
    .join("\t")
}

/// Parse one probe output line into an `RpcEntry`.
///
/// Expected format: `<description>\t<to_peer_hex>\t<from_peer_hex>`
fn parse_rpc_line(input: &RpcInput, line: &str) -> Result<RpcEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 3 {
        return Err(format!(
            "malformed probe output for {:?}: {line:?}",
            input.description
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    Ok(RpcEntry {
        description: input.description.clone(),
        wire_to_peer_hex: parts[1].to_string(),
        wire_from_peer_hex: parts[2].to_string(),
    })
}

/// Regenerate the rizer-rpc differential oracle by driving
/// `oracles/rpc/probe.erl` against real OTP `erl` subprocesses.
///
/// Requires OTP (`escript`, `erl`, `epmd`) on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_rpc_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(RPC_PROBE_REL);
    let output = dir.join(RPC_ORACLE_REL);

    let inputs: Vec<RpcInput> = load_inputs(&dir.join(RPC_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(rpc_input_to_tsv).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<RpcEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_rpc_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# rpc_oracle.toml -- committed differential oracle for rizer-rpc\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-rpc-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/rpc/probe.erl\n\
         # Inputs:      crates/xtask/oracles/rpc/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description        -- human-readable scenario label\n\
         #   wire_to_peer_hex   -- hex-encoded bytes the probe (acceptor) sent\n\
         #   wire_from_peer_hex -- hex-encoded bytes the OTP node (initiator) sent\n\
         #\n\
         # Reproducibility caveat: handshake bytes carry a non-deterministic\n\
         # random challenge. The Rust oracle test asserts structural decoding\n\
         # (RegSend to rex, gen_call/gen_cast envelope shape) rather than\n\
         # byte-equality.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} rpc oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::RpcInput;

    #[test]
    fn rpc_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nscenario_op = \"call\"\nmodule = \"erlang\"\nfunction = \"node\"\nargs = \"[]\"\ncookie = \"x\"\ntypo = 1\n";
        let result: Result<RpcInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "RpcInput must reject unknown field");
    }
}
