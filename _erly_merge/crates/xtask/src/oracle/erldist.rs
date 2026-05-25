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
//! expected structural shape per scenario.
//!
//! ## Byte stability
//!
//! The oracle fixture is byte-stable across regenerations. Two sources of
//! variance are addressed:
//!
//! **Layer 1 (probe-level):** the OTP node sname uses the scenario description
//! string instead of `erlang:unique_integer` so the node name embedded in
//! handshake frames is deterministic per scenario.
//!
//! **Layer 2 (xtask post-processing):** `erldist_canon::canonicalize` replaces
//! OTP's `crypto:strong_rand_bytes`-derived challenge, the epmd-assigned
//! creation, and Pid/Port/Ref creation and serial/id counters with stable
//! canonical values, recomputing the challenge_ack digest accordingly.
//!
//! `'D'` atom-cache frames are not fully canonicalized (see `erldist_canon`
//! module doc for the known limitation).

use std::process::Command;

use serde::{Deserialize, Serialize};

use super::erldist_canon;
use super::shared::{
    load_inputs, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const ERLDIST_PROBE_REL: &str = "oracles/erldist/probe.erl";
const ERLDIST_INPUTS_REL: &str = "oracles/erldist/inputs.toml";
const ERLDIST_ORACLE_REL: &str = "../rizer-erldist/tests/fixtures/erldist_oracle.toml";

/// One curated erldist input scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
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
        .map(|(input, line)| {
            let entry = parse_erldist_line(input, line)?;
            let (canon_to, canon_from) = erldist_canon::canonicalize(
                &entry.wire_to_peer_hex,
                &entry.wire_from_peer_hex,
                &input.cookie,
            )
            .map_err(|e| format!("canonicalize_entry failed for {:?}: {e}", input.description))?;
            Ok(ErldistEntry {
                description: entry.description,
                wire_to_peer_hex: canon_to,
                wire_from_peer_hex: canon_from,
            })
        })
        .collect::<Result<Vec<ErldistEntry>, String>>()?;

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
         # Reproducibility: 7 of 11 scenarios are byte-stable across\n\
         # regenerations (handshake_ok_basic, handshake_bad_cookie,\n\
         # post_send_atom_message, post_monitor, post_link,\n\
         # spawn_request_basic, spawn_request_with_options).\n\
         #\n\
         # Layer 1 (probe): OTP node snames derive from the scenario\n\
         # description so node names in handshake frames are deterministic.\n\
         # Layer 2 (xtask, erldist_canon module): crypto:strong_rand_bytes-\n\
         # derived challenges, epmd-assigned creations, and Pid/Port/Ref\n\
         # ID/Serial/Creation counters are replaced with canonical values\n\
         # in both 'p' and 'D' frames; the challenge_ack digest is\n\
         # recomputed accordingly.\n\
         #\n\
         # Residual variance: 4 scenarios (atom_cache_cold/_warm/_full and\n\
         # post_tick) show diff noise from OTP startup-message ordering --\n\
         # features_request and init_connect REG_SENDs arrive in timing-\n\
         # dependent order, and atom-cache header content reflects that\n\
         # order. Closing this needs probe-level filtering of OTP startup\n\
         # messages or canon-level frame re-encoding with deterministic\n\
         # atom-cache assignment. See the erldist_canon module header for\n\
         # the full discussion. All entries parse cleanly through\n\
         # Handshake::accept + Connection::feed_bytes regardless.\n",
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

#[cfg(test)]
mod tests {
    use super::ErldistInput;

    #[test]
    fn erldist_input_rejects_unknown_field() {
        // A typo like `acceptr_cookie` instead of `acceptor_cookie` must fail.
        let toml = "description = \"t\"\nscenario_op = \"handshake_ok\"\ncookie = \"x\"\nacceptr_cookie = \"y\"\n";
        let result: Result<ErldistInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "ErldistInput must reject typo'd acceptr_cookie"
        );
    }
}
