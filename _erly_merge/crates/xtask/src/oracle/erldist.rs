//! Erldist oracle (rizer-erldist handshake + dist-message state machine
//!                 vs real OTP distribution wire bytes)
//!
//! The probe acts as a TCP acceptor, runs the OTP distribution handshake
//! against real OTP `erl` subprocesses, and captures the raw byte streams
//! in both directions. Each oracle entry carries the full byte exchange for
//! one curated scenario (handshake completion, bad-cookie rejection, and
//! several post-handshake control messages).
//!
//! The Rust oracle test drives our Handshake::accept state machine over the
//! wire_from_peer_hex bytes and asserts the emitted HandshakeEvents match the
//! expected structural shape per scenario. Because handshake bytes carry
//! non-deterministic random challenges, the test asserts structural decoding
//! rather than byte equality on handshake-carrying entries.

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const ERLDIST_PROBE_REL: &str = "oracles/erldist/probe.erl";
const ERLDIST_INPUTS_REL: &str = "oracles/erldist/inputs.toml";
const ERLDIST_ORACLE_REL: &str = "../rizer-erldist/tests/fixtures/erldist_oracle.toml";

/// One curated erldist input scenario.
#[derive(Debug, Deserialize)]
struct ErldistInput {
    description: String,
    scenario_op: String,
    cookie: String,
    #[serde(default)]
    acceptor_cookie: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct ErldistEntry {
    /// Human-readable scenario label.
    description: String,
    /// Hex-encoded bytes the probe (acceptor) sent to OTP.
    wire_to_peer_hex: String,
    /// Hex-encoded bytes the OTP node (initiator) sent to the probe.
    wire_from_peer_hex: String,
}

/// Convert an `ErldistInput` to the TSV line sent to the probe on stdin.
///
/// Format: `<description>\t<scenario_op>=<op>\t<cookie>=<c>[\t<key>=<val>...]`
fn erldist_input_to_tsv(input: &ErldistInput) -> String {
    let mut parts = vec![
        input.description.clone(),
        format!("scenario_op={}", input.scenario_op),
        format!("cookie={}", input.cookie),
    ];
    if let Some(ref ac) = input.acceptor_cookie {
        parts.push(format!("acceptor_cookie={ac}"));
    }
    if let Some(ref t) = input.target {
        parts.push(format!("target={t}"));
    }
    if let Some(ref m) = input.message {
        parts.push(format!("message={m}"));
    }
    parts.join("\t")
}

/// Parse one probe output line into an `ErldistEntry`.
///
/// Expected format: `<description>\t<to_peer_hex>\t<from_peer_hex>`
fn parse_erldist_line(input: &ErldistInput, line: &str) -> Result<ErldistEntry, String> {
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
    Ok(ErldistEntry {
        description: input.description.clone(),
        wire_to_peer_hex: parts[1].to_string(),
        wire_from_peer_hex: parts[2].to_string(),
    })
}

/// Regenerate the rizer-erldist differential oracle by driving
/// `oracles/erldist/probe.erl` against real OTP `erl` subprocesses.
///
/// Requires OTP (`escript`, `erl`, `epmd`) on `PATH` (pinned via
/// `mise.toml`). See ADR 0008.
pub fn gen_erldist_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(ERLDIST_PROBE_REL);
    let output = dir.join(ERLDIST_ORACLE_REL);

    let inputs: Vec<ErldistInput> = load_inputs(&dir.join(ERLDIST_INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(erldist_input_to_tsv).collect();

    let release = otp_release()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ErldistEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_erldist_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# erldist_oracle.toml -- committed differential oracle for rizer-erldist\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-erldist-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/erldist/probe.erl\n\
         # Inputs:      crates/xtask/oracles/erldist/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description        -- human-readable scenario label\n\
         #   wire_to_peer_hex   -- hex-encoded bytes the probe (acceptor) sent\n\
         #   wire_from_peer_hex -- hex-encoded bytes the OTP node (initiator) sent\n\
         #\n\
         # Reproducibility caveat: handshake bytes carry a non-deterministic\n\
         # random challenge, so byte-equality holds only for tick frames and\n\
         # fully-deterministic post-handshake messages. The Rust oracle test\n\
         # asserts structural decoding rather than byte-equality on\n\
         # wire_*_hex for handshake-carrying entries.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} erldist oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}
