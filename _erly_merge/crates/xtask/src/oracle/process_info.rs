//! process_info oracle (erly-process-info BIF decoders vs the real OTP
//!                      `erlang:process_info/1,2`, `erlang:processes/0`,
//!                      and `erlang:process_flag/3`)
//!
//! The probe (`oracles/process-info/probe.erl`) starts one real OTP peer
//! node via the `peer` module. It spawns three long-lived target pids:
//!
//!   - `TargetPid`  -- anonymous, no registered name, empty dictionary
//!     (also the `process_flag_local` scenario's target)
//!   - `NamedPid`   -- registered as `oracle_named`
//!   - `DictPid`    -- process dictionary holds `{oracle_key, oracle_value}`
//!
//! The `process_flag_nonlocal` scenario targets the escript's own
//! control-node pid (`self()` inside the probe), which is never local to
//! the peer node.
//!
//! For each scenario the probe:
//!
//!   1. Invokes the declared BIF (or variant) via `rpc:call/4`, capturing
//!      the raw rpc reply -- the exact wire shape the erly-process-info
//!      decoders will see.
//!   2. Emits one TSV line: `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-process-info/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` decoder, and asserts the typed result against
//! the scenario's declared shape.
//!

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/process-info/probe.erl";
const INPUTS_REL: &str = "oracles/process-info/inputs.toml";
const ORACLE_REL: &str = "../erly-process-info/tests/fixtures/process_info_oracle.toml";

/// One curated process_info oracle scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessInfoInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// Scenario type: `processes` | `all_items` | `single_item` |
    /// `multi_item` | `named_pid` | `unregistered_name` | `dict_pid` |
    /// `dead_pid` | `process_flag_local` | `process_flag_nonlocal`.
    scenario: String,
    /// Scenario-specific data: Item atom, comma-separated Items,
    /// or `-` (for scenarios that need no extra args).
    extra: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct ProcessInfoEntry {
    /// Human-readable scenario label.
    description: String,
    /// Scenario type (mirrors input, for provenance).
    scenario: String,
    /// Scenario extra field (mirrors input, for provenance).
    extra: String,
    /// `term_to_binary` hex of the raw rpc:call reply.
    reply_hex: String,
}

fn input_to_tsv(input: &ProcessInfoInput) -> String {
    format!("{}\t{}\t{}", input.description, input.scenario, input.extra)
}

fn parse_line(input: &ProcessInfoInput, line: &str) -> Result<ProcessInfoEntry, String> {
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
    Ok(ProcessInfoEntry {
        description: input.description.clone(),
        scenario: input.scenario.clone(),
        extra: input.extra.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-process-info differential oracle by driving
/// `oracles/process-info/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), an
/// `epmd` reachable (the probe launches a daemon), and the `peer` module
/// (available since OTP 25).
pub fn gen_process_info_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<ProcessInfoInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<ProcessInfoEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# process_info_oracle.toml -- committed differential oracle for\n\
         # erly-process-info's BIF decoders\n\
         # (parse_process_info_reply / parse_processes_reply /\n\
         # parse_process_flag_save_calls_reply).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-process-info-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/process-info/probe.erl\n\
         # Inputs:  crates/xtask/oracles/process-info/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   scenario     -- probe scenario type\n\
         #   extra        -- scenario-specific args or '-'\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} process-info oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ProcessInfoInput;

    #[test]
    fn process_info_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    scenario = \"single_item\"\n\
                    extra = \"memory\"\n\
                    typo = 1\n";
        let result: Result<ProcessInfoInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "ProcessInfoInput must reject unknown field"
        );
    }
}
