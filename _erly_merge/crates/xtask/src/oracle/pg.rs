//! pg oracle (erly-pg BIF decoders vs the real OTP `pg` module)
//!
//! The probe (`oracles/pg/probe.erl`) starts one real OTP peer node via
//! the `peer` module. Before running scenarios it:
//!
//!   1. Starts a named pg scope (`oracle_scope`) on the peer from a holder
//!      process so the scope is not linked to the `peer:call` trampoline.
//!   2. Spawns two long-lived member pids via `timer:sleep/1` (a real MFA,
//!      not a closure, so the spawn works across the dist boundary).
//!   3. Joins both members into `oracle_group_a` and one member into
//!      `oracle_group_b`; leaves `oracle_group_empty` empty.
//!
//! For each scenario the probe:
//!
//!   1. Invokes the declared BIF via `rpc:call(PeerNode, ...)`, capturing
//!      the raw reply with its rpc exception-wrapping intact.
//!   2. Emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-pg/tests/oracle.rs`) decodes the
//! captured `reply_hex` bytes with erly-etf, feeds them through the matching
//! `parse_*_reply` decoder, and asserts typed results against the scenario's
//! declared inputs.
//!
//! Pid identity is run-specific. The oracle test pins list cardinality, not
//! byte-equal pids: it decodes the pids from the captured bytes and checks
//! that the returned `Vec<Pid>` length matches the expected count. This is
//! self-consistent (same captured bytes, same pids) and stable across
//! regenerations. See ADR 0008 for the oracle discipline.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/pg/probe.erl";
const INPUTS_REL: &str = "oracles/pg/inputs.toml";
const ORACLE_REL: &str = "../erly-pg/tests/fixtures/pg_oracle.toml";

/// One curated pg oracle scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PgInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// BIF variant to call (see probe.erl for the full list).
    bif: String,
    /// Always "-"; scope and group are hardcoded in the probe.
    call_arg: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct PgEntry {
    /// Human-readable scenario label.
    description: String,
    /// The BIF variant called (mirrors input, for provenance).
    bif: String,
    /// The call_arg passed (for provenance).
    call_arg: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &PgInput) -> String {
    format!("{}\t{}\t{}", input.description, input.bif, input.call_arg)
}

fn parse_line(input: &PgInput, line: &str) -> Result<PgEntry, String> {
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
    Ok(PgEntry {
        description: input.description.clone(),
        bif: input.bif.clone(),
        call_arg: input.call_arg.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-pg differential oracle by driving
/// `oracles/pg/probe.erl` against the pinned OTP via `mise exec`.
///
/// The probe starts a `pg` scope on the peer, populates known groups with
/// long-lived member pids, and captures the raw `rpc:call` reply for each
/// scenario. Requires the `mise.toml`-pinned OTP installed (`mise install`),
/// a reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25). See ADR 0008.
pub fn gen_pg_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<PgInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<PgEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# pg_oracle.toml -- committed differential oracle for erly-pg's\n\
         # BIF decoders (which_groups, get_members, get_local_members).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-pg-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/pg/probe.erl\n\
         # Inputs:  crates/xtask/oracles/pg/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   bif          -- BIF variant called\n\
         #   call_arg     -- always \"-\"\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} pg oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::PgInput;

    #[test]
    fn pg_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    bif = \"which_groups_default\"\n\
                    call_arg = \"-\"\n\
                    typo = 1\n";
        let result: Result<PgInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "PgInput must reject unknown field");
    }
}
