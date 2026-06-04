//! cluster-ets oracle (erly-cluster ets submodule inline parsers vs real OTP)
//!
//! The probe (`oracles/cluster-ets/probe.erl`) starts one real OTP peer node
//! via the `peer` module. Before running scenarios it creates four ETS tables
//! with distinct properties on the peer:
//!
//!   - `oracle_named_set`     (named, public, set)
//!   - `oracle_named_bag`     (named, protected, bag)
//!   - `oracle_named_ordered` (named, private, ordered_set)
//!   - an unnamed set table   (reference-identified, public)
//!
//! One table (`oracle_named_set`) is fixed via `ets:safe_fixtable/2` so the
//! fixation-state scenarios yield non-trivial `Fixed` replies.
//!
//! For each scenario the probe:
//!
//!   1. Invokes the declared operation via `rpc:call(PeerNode, ...)`.
//!   2. Emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-cluster/tests/oracle_ets.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `ets` inline parser, and asserts typed results against the
//! scenario's declared `op`.
//!
//! See ADR 0008 for the oracle discipline.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/cluster-ets/probe.erl";
const INPUTS_REL: &str = "oracles/cluster-ets/inputs.toml";
const ORACLE_REL: &str = "../erly-cluster/tests/fixtures/cluster_ets_oracle.toml";

/// One curated cluster-ets scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterEtsInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// Operation to invoke (see probe.erl for the full op list).
    op: String,
    /// Call arg or `-` when unused.
    call_arg: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct ClusterEtsEntry {
    /// Human-readable scenario label.
    description: String,
    /// The operation that was invoked (mirrors input, for provenance).
    op: String,
    /// The call_arg passed (for provenance).
    call_arg: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &ClusterEtsInput) -> String {
    format!("{}\t{}\t{}", input.description, input.op, input.call_arg)
}

fn parse_line(input: &ClusterEtsInput, line: &str) -> Result<ClusterEtsEntry, String> {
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
    Ok(ClusterEtsEntry {
        description: input.description.clone(),
        op: input.op.clone(),
        call_arg: input.call_arg.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-cluster ets differential oracle by driving
/// `oracles/cluster-ets/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25). See ADR 0008.
pub fn gen_cluster_ets_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<ClusterEtsInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ClusterEtsEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# cluster_ets_oracle.toml -- committed differential oracle for\n\
         # erly-cluster's inline ets reply parsers (all, info, fixed, fixation).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cluster-ets-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/cluster-ets/probe.erl\n\
         # Inputs:  crates/xtask/oracles/cluster-ets/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   op           -- operation called\n\
         #   call_arg     -- call arg or '-'\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} cluster-ets oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ClusterEtsInput;

    #[test]
    fn cluster_ets_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    op = \"all\"\n\
                    call_arg = \"-\"\n\
                    typo = 1\n";
        let result: Result<ClusterEtsInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "ClusterEtsInput must reject unknown field");
    }
}
