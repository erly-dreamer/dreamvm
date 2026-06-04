//! cluster-mutate oracle (erly-cluster-mutate inline verb reply parsers vs
//!                         the real OTP runtime)
//!
//! The probe (`oracles/cluster-mutate/probe.erl`) starts one real OTP peer
//! node via the `peer` module. For each scenario the probe:
//!
//!   1. Applies declared setup ops (spawn_looper, trap_exit_false, etc.) via
//!      `peer:call` on the peer so the target state is ready.
//!   2. Invokes the declared BIF via `rpc:call(PeerNode, ...)`, capturing
//!      the raw reply with its exception-wrapping intact.
//!   3. Emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-cluster-mutate/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching inline reply parser, and asserts typed results.
//!
//! See ADR 0008 for the oracle discipline.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/cluster-mutate/probe.erl";
const INPUTS_REL: &str = "oracles/cluster-mutate/inputs.toml";
const ORACLE_REL: &str = "../erly-cluster-mutate/tests/fixtures/cluster_mutate_oracle.toml";

/// One curated cluster-mutate scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterMutateInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// The BIF to call (maps to `invoke_bif/3` in the probe).
    bif: String,
    /// `;`-separated setup ops applied before the BIF call.
    /// Forms: `spawn_named`, `kill_cm_looper`, `unregister_safe`,
    /// `suspend_cm_looper`, `start_oracle_app`, `stop_oracle_app`.
    setup: String,
    /// BIF-specific call arg (unused for most scenarios; `-` by convention).
    call_arg: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct ClusterMutateEntry {
    /// Human-readable scenario label.
    description: String,
    /// The BIF that was called.
    bif: String,
    /// Setup ops applied before the call (for provenance).
    setup: String,
    /// Call arg (for provenance).
    call_arg: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &ClusterMutateInput) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        input.description, input.bif, input.setup, input.call_arg
    )
}

fn parse_line(input: &ClusterMutateInput, line: &str) -> Result<ClusterMutateEntry, String> {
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
    Ok(ClusterMutateEntry {
        description: input.description.clone(),
        bif: input.bif.clone(),
        setup: input.setup.clone(),
        call_arg: input.call_arg.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-cluster-mutate differential oracle by driving
/// `oracles/cluster-mutate/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25). See ADR 0008.
pub fn gen_cluster_mutate_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<ClusterMutateInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ClusterMutateEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# cluster_mutate_oracle.toml -- committed differential oracle for\n\
         # erly-cluster-mutate's inline verb reply parsers (exit, process_flag,\n\
         # suspend_process, resume_process, register, unregister,\n\
         # application:start, application:stop).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-cluster-mutate-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/cluster-mutate/probe.erl\n\
         # Inputs:  crates/xtask/oracles/cluster-mutate/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   bif          -- BIF called\n\
         #   setup        -- setup ops applied before the call\n\
         #   call_arg     -- BIF arg ('-' when unused)\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} cluster-mutate oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ClusterMutateInput;

    #[test]
    fn cluster_mutate_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    bif = \"exit_alive\"\n\
                    setup = \"\"\n\
                    call_arg = \"-\"\n\
                    typo = 1\n";
        let result: Result<ClusterMutateInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "ClusterMutateInput must reject unknown field"
        );
    }
}
