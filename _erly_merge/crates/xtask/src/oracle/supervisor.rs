//! supervisor oracle (erly-supervisor BIF decoders vs the real OTP
//!                    `supervisor` module)
//!
//! The probe (`oracles/supervisor/probe.erl`) starts one real OTP peer
//! node via the `peer` module. For each scenario the probe:
//!
//!   1. Compiles a fresh `oracle_sup_cb` supervisor callback module and
//!      loads it on the peer via `code:load_binary/3`. The callback
//!      returns the declared strategy and child specs from `init/1`.
//!   2. Starts a new supervisor instance with a unique registered name
//!      so scenarios are fully isolated.
//!   3. Applies any declared setup ops (e.g. `terminate_child`, `delete_child`,
//!      `start_child` on a simple_one_for_one) via `peer:call`.
//!   4. Invokes the declared BIF via `rpc:call(PeerNode, ...)`, capturing
//!      the raw reply with its exception-wrapping intact.
//!   5. Stops the supervisor, then emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-supervisor/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` decoder, and asserts typed results against the
//! scenario's declared inputs.
//!
//! See ADR 0008 for the oracle discipline.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/supervisor/probe.erl";
const INPUTS_REL: &str = "oracles/supervisor/inputs.toml";
const ORACLE_REL: &str = "../erly-supervisor/tests/fixtures/supervisor_oracle.toml";

/// One curated supervisor scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SupervisorInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// Supervisor strategy: `one_for_one` | `simple_one_for_one`.
    strategy: String,
    /// `;`-separated `name:type` child specs for the supervisor init.
    /// Empty string means no static children (used for simple_one_for_one).
    children: String,
    /// `;`-separated setup ops applied before the BIF call.
    /// Forms: `start_child_soo:X`, `terminate_child:ID`, `delete_child:ID`.
    /// Empty string means no setup.
    setup_ops: String,
    /// The BIF to call: `which_children` | `count_children` | `get_childspec`
    /// | `get_callback_module` | `start_child` | `restart_child`
    /// | `terminate_child` | `delete_child`.
    bif: String,
    /// BIF-specific call args (child id atom string, or `-` when unused).
    call_args: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct SupervisorEntry {
    /// Human-readable scenario label.
    description: String,
    /// Supervisor strategy used for this scenario.
    strategy: String,
    /// Child specs declared in the supervisor init.
    children: String,
    /// Setup ops applied before the BIF call (for provenance).
    setup_ops: String,
    /// The BIF that was called.
    bif: String,
    /// The call_args passed (for provenance and test reconstruction).
    call_args: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &SupervisorInput) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        input.description,
        input.strategy,
        input.children,
        input.setup_ops,
        input.bif,
        input.call_args
    )
}

fn parse_line(input: &SupervisorInput, line: &str) -> Result<SupervisorEntry, String> {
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
    Ok(SupervisorEntry {
        description: input.description.clone(),
        strategy: input.strategy.clone(),
        children: input.children.clone(),
        setup_ops: input.setup_ops.clone(),
        bif: input.bif.clone(),
        call_args: input.call_args.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-supervisor differential oracle by driving
/// `oracles/supervisor/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25). See ADR 0008.
pub fn gen_supervisor_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<SupervisorInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<SupervisorEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# supervisor_oracle.toml -- committed differential oracle for\n\
         # erly-supervisor's BIF decoders (which_children, count_children,\n\
         # get_childspec, get_callback_module, start_child, restart_child,\n\
         # terminate_child, delete_child).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-supervisor-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/supervisor/probe.erl\n\
         # Inputs:  crates/xtask/oracles/supervisor/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   strategy     -- supervisor strategy\n\
         #   children     -- 'name:type;...' child specs\n\
         #   setup_ops    -- ops applied before the call\n\
         #   bif          -- BIF called\n\
         #   call_args    -- BIF arg (child id or '-')\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} supervisor oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SupervisorInput;

    #[test]
    fn supervisor_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    strategy = \"one_for_one\"\n\
                    children = \"\"\n\
                    setup_ops = \"\"\n\
                    bif = \"which_children\"\n\
                    call_args = \"-\"\n\
                    typo = 1\n";
        let result: Result<SupervisorInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "SupervisorInput must reject unknown field");
    }
}
