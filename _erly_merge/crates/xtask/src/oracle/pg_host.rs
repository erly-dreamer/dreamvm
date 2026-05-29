//! pg-host oracle (erly-pg-host peer-broadcast state machine vs the real
//!                 OTP `pg` / `data_publisher` protocol, OTP 29+)
//!
//! The probe (`oracles/pg-host/probe.erl`) starts two real OTP nodes via the
//! `peer` module. Node A runs the OTP `pg` scope; we drive a join/leave
//! sequence on it. Node B captures, in two passes:
//!
//!   1. The exact protocol terms A sends to a faithful recorder peer
//!      registered under the scope name (`discover` / `local_data` / `update`),
//!      as `term_to_binary` hex.
//!   2. The membership a *real* OTP B scope converges to after the same A
//!      operations (`get_members` / `get_local_members` per group).
//!
//! The Rust oracle test (`crates/erly-pg-host-tokio/tests/oracle.rs`) decodes
//! the captured A->B terms with erly-etf, feeds them through `PgHost`'s state
//! machine, and asserts `PgHost`'s overlay view matches the captured OTP-B
//! membership shape (per-group cardinality, empty local view).
//!
//! Reproducibility caveat: pid identity differs run-to-run and between the
//! two passes, so the oracle pins per-group membership *cardinality* and the
//! protocol *message tags / shapes*, not byte-equal pids across passes. The
//! Rust test checks `PgHost`'s members against the pids carried in the same
//! captured bytes (identity is self-consistent there) and checks the group
//! cardinality against OTP-B. See ADR 0008.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/pg-host/probe.erl";
const INPUTS_REL: &str = "oracles/pg-host/inputs.toml";
const ORACLE_REL: &str = "../erly-pg-host-tokio/tests/fixtures/pg_host_oracle.toml";

/// One curated pg-host scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PgHostInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// `;`-separated op list, each `join:GROUP:N` or `leave:GROUP:N`, where
    /// `N` indexes a per-scenario pool of member pids on node A.
    ops: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct PgHostEntry {
    /// Human-readable scenario label.
    description: String,
    /// The op list driven on node A (mirrors the input, for provenance).
    ops: String,
    /// Comma-separated `term_to_binary` hex of each protocol term node A sent
    /// to the recorder peer, in order (`discover` / `local_data` / `update`).
    messages_hex: String,
    /// `get_members` on the real OTP B scope: `group=pidhex|pidhex;group2=...`.
    members: String,
    /// `get_local_members` on the real OTP B scope (expected empty: A's
    /// members are remote to B).
    local_members: String,
}

fn input_to_tsv(input: &PgHostInput) -> String {
    format!("{}\t{}", input.description, input.ops)
}

fn parse_line(input: &PgHostInput, line: &str) -> Result<PgHostEntry, String> {
    let parts: Vec<&str> = line.splitn(4, '\t').collect();
    if parts.len() < 4 {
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
    Ok(PgHostEntry {
        description: input.description.clone(),
        ops: input.ops.clone(),
        messages_hex: parts[1].to_string(),
        members: parts[2].to_string(),
        local_members: parts[3].to_string(),
    })
}

/// Regenerate the erly-pg-host differential oracle by driving
/// `oracles/pg-host/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`) and an
/// `epmd` reachable (the probe launches a daemon). The `pg` /
/// `data_publisher` protocol form is OTP 29+, so the canonical pin must be
/// OTP 29 or later. See ADR 0008.
pub fn gen_pg_host_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<PgHostInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<PgHostEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# pg_host_oracle.toml -- committed differential oracle for\n\
         # erly-pg-host-{{blocking,tokio}}'s cross-node peer-broadcast.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-pg-host-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/pg-host/probe.erl\n\
         # Inputs:  crates/xtask/oracles/pg-host/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description   -- scenario label\n\
         #   ops           -- the join/leave op list driven on node A\n\
         #   messages_hex  -- CSV of term_to_binary hex for each protocol term\n\
         #                    A sent the recorder peer (discover/local_data/update)\n\
         #   members       -- get_members on a real OTP B scope: group=pid|pid;...\n\
         #   local_members -- get_local_members on B (members are remote: empty)\n\
         #\n\
         # Reproducibility caveat: pids differ run-to-run and between passes;\n\
         # the Rust test pins protocol message shapes and per-group\n\
         # membership cardinality, not byte-equal pids across passes.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} pg-host oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::PgHostInput;

    #[test]
    fn pg_host_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nops = \"join:g:1\"\ntypo = 1\n";
        let result: Result<PgHostInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "PgHostInput must reject unknown field");
    }
}
