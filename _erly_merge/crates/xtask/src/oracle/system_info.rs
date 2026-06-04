//! system_info oracle (erly-system-info BIF decoders vs the real OTP runtime)
//!
//! The probe (`oracles/system-info/probe.erl`) starts one real OTP peer
//! node via the `peer` module. For each scenario the probe:
//!
//!   1. Invokes the declared BIF via `rpc:call/4` (with the peer node name),
//!      capturing the raw rpc reply with exception-wrapping intact.
//!      This is the wire shape the erly-system-info decoders will see.
//!   2. Emits one TSV line:
//!      `<description>\t<reply_hex>\t<call_arg>`
//!
//! The Rust oracle test (`crates/erly-system-info/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` decoder, and asserts the typed variant shape
//! against the declared `bif` + `call_arg`.
//!
//! Design note: the oracle pins the SHAPE of the decoded value, not
//! run-specific integers (scheduler counts, memory bytes, timestamps).
//! Deterministic keys (`otp_release`) pin byte-exact via the string value
//! embedded in the hex. Shape assertions (boolean, emu_flavor, etc.) are
//! permanently stable across OTP patch versions.
//!
//! See ADR 0008 for the oracle discipline.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/system-info/probe.erl";
const INPUTS_REL: &str = "oracles/system-info/inputs.toml";
const ORACLE_REL: &str = "../erly-system-info/tests/fixtures/system_info_oracle.toml";

/// One curated system_info scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SystemInfoInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// BIF to call: `system_info` | `statistics` | `memory` | `memory_one`
    /// | `nodes`.
    bif: String,
    /// Atom arg for the BIF, or `-` for no-arg forms (`memory/0`, `nodes/0`).
    call_arg: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct SystemInfoEntry {
    /// Human-readable scenario label.
    description: String,
    /// The BIF that was called (mirrors input, for provenance).
    bif: String,
    /// The call_arg passed (for provenance and test reconstruction).
    call_arg: String,
    /// `term_to_binary` hex of the raw rpc:call reply.
    reply_hex: String,
}

fn input_to_tsv(input: &SystemInfoInput) -> String {
    format!("{}\t{}\t{}", input.description, input.bif, input.call_arg)
}

fn parse_line(input: &SystemInfoInput, line: &str) -> Result<SystemInfoEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() < 3 {
        return Err(format!(
            "malformed probe output for {:?}: expected 3 tab-separated fields, \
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
    Ok(SystemInfoEntry {
        description: input.description.clone(),
        bif: input.bif.clone(),
        call_arg: input.call_arg.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-system-info differential oracle by driving
/// `oracles/system-info/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), an
/// `epmd` reachable (the probe launches a daemon), and the `peer` module
/// (available since OTP 25). See ADR 0008.
pub fn gen_system_info_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<SystemInfoInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<SystemInfoEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# system_info_oracle.toml -- committed differential oracle for\n\
         # erly-system-info's BIF decoders (system_info/1, statistics/1,\n\
         # memory/0,1, nodes/0).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-system-info-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/system-info/probe.erl\n\
         # Inputs:  crates/xtask/oracles/system-info/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description -- scenario label\n\
         #   bif         -- system_info | statistics | memory | memory_one | nodes\n\
         #   call_arg    -- atom arg or '-' for no-arg BIFs\n\
         #   reply_hex   -- term_to_binary hex of the raw rpc:call reply\n\
         #\n\
         # The Rust oracle test asserts the SHAPE of the decoded value\n\
         # (variant discriminant), not run-specific runtime integers.\n\
         # Deterministic keys (otp_release) are asserted byte-exact;\n\
         # bounds-only assertions apply to environment-specific values\n\
         # (scheduler counts, memory bytes, timestamps).\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} system-info oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SystemInfoInput;

    #[test]
    fn system_info_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    bif = \"system_info\"\n\
                    call_arg = \"otp_release\"\n\
                    typo = 1\n";
        let result: Result<SystemInfoInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "SystemInfoInput must reject unknown field");
    }
}
