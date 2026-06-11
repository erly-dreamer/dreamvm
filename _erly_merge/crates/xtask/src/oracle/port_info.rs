//! port_info oracle (erly-port-info BIF decoders vs the real OTP
//!                    `erlang:ports/0`, `erlang:port_info/1`, and
//!                    `erlang:port_info/2`)
//!
//! The probe (`oracles/port-info/probe.erl`) opens one live `cat` port
//! (spawned, so it carries a real os_pid) and owns it on the escript's
//! own long-lived main process. A second port is opened then closed to
//! produce the dead-port `undefined` reply.
//!
//! For each scenario the probe:
//!
//!   1. Invokes the declared BIF (`ports/0`, `port_info/1`, or
//!      `port_info/2`), capturing the raw reply -- the exact term shape
//!      the erly-port-info decoders will see once round-tripped through
//!      ETF.
//!   2. Emits one TSV line: `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-port-info/tests/oracle.rs`)
//! decodes the captured `reply_hex` bytes with erly-etf, feeds them
//! through the matching `parse_*_reply` decoder, and asserts the typed
//! result against the scenario's declared shape.
//!
//! See ADR 0008 for the oracle discipline.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/port-info/probe.erl";
const INPUTS_REL: &str = "oracles/port-info/inputs.toml";
const ORACLE_REL: &str = "../erly-port-info/tests/fixtures/port_info_oracle.toml";

/// One curated port_info oracle scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortInfoInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// Scenario type: `ports_all` | `info1` | `info2` |
    /// `info2_regname_absent` | `info2_regname_present` |
    /// `dead_info1` | `dead_info2`.
    scenario: String,
    /// Scenario-specific data: the Item atom (for `info2`) or `-`.
    extra: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct PortInfoEntry {
    /// Human-readable scenario label.
    description: String,
    /// Scenario type (mirrors input, for provenance).
    scenario: String,
    /// Scenario extra field (mirrors input, for provenance).
    extra: String,
    /// `term_to_binary` hex of the raw BIF reply.
    reply_hex: String,
}

fn input_to_tsv(input: &PortInfoInput) -> String {
    format!("{}\t{}\t{}", input.description, input.scenario, input.extra)
}

fn parse_line(input: &PortInfoInput, line: &str) -> Result<PortInfoEntry, String> {
    let parts: Vec<&str> = line.splitn(2, '\t').collect();
    if parts.len() < 2 {
        return Err(format!(
            "malformed probe output for {:?}: expected 2 tab-separated fields, \
             got {}: {line:?}",
            input.description,
            parts.len()
        ));
    }
    if parts[0] != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, parts[0]
        ));
    }
    Ok(PortInfoEntry {
        description: input.description.clone(),
        scenario: input.scenario.clone(),
        extra: input.extra.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-port-info differential oracle by driving
/// `oracles/port-info/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`). The
/// probe opens and queries a live `cat` port; no peer node or `epmd` is
/// needed. See ADR 0008.
pub fn gen_port_info_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<PortInfoInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<PortInfoEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# port_info_oracle.toml -- committed differential oracle for\n\
         # erly-port-info's BIF decoders (parse_ports_reply /\n\
         # parse_port_info_reply / parse_port_info_item_reply).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-port-info-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/port-info/probe.erl\n\
         # Inputs:  crates/xtask/oracles/port-info/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   scenario     -- probe scenario type\n\
         #   extra        -- the port_info/2 Item atom or '-'\n\
         #   reply_hex    -- term_to_binary hex of the raw BIF reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} port-info oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::PortInfoInput;

    #[test]
    fn port_info_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    scenario = \"info2\"\n\
                    extra = \"id\"\n\
                    typo = 1\n";
        let result: Result<PortInfoInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "PortInfoInput must reject unknown field");
    }
}
