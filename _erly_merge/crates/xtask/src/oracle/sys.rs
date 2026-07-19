//! sys oracle (erly-sys BIF decoders vs the real OTP `sys` module)
//!
//! The probe (`oracles/sys/probe.erl`) starts one real OTP peer node via
//! the `peer` module. For each scenario the probe:
//!
//!   1. Compiles a fresh `oracle_sys_cb` gen_server callback module and a
//!      `sys_holder` keeper module, loads them on the peer via
//!      `code:load_binary/3`.
//!   2. Starts a new gen_server instance with a unique registered name so
//!      scenarios are fully isolated. Uses `sys_holder` so the gen_server
//!      is not linked to the peer:call trampoline.
//!   3. Applies any declared setup ops (`suspend`, `log_on`) via peer:call
//!      on the peer node.
//!   4. Invokes the declared sys BIF via `rpc:call(PeerNode, sys, ...)`,
//!      capturing the raw reply with its exception-wrapping intact.
//!   5. Stops the gen_server, then emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-sys/tests/oracle.rs`) decodes the
//! captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` decoder, and asserts typed results against the
//! scenario's declared inputs.
//!
//! `log/2` and `statistics/2` are deferred (setup-then-read fixture
//! orchestration is not yet supported by the xtask oracle framework). See
//! `docs/crates/erly-sys.md` Deferred section for the engineering reason.

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/sys/probe.erl";
const INPUTS_REL: &str = "oracles/sys/inputs.toml";
const ORACLE_REL: &str = "../erly-sys/tests/fixtures/sys_oracle.toml";

/// One curated sys scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SysInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// `;`-separated setup ops applied before the BIF call (`suspend`,
    /// `log_on`). Empty string means no setup.
    setup_ops: String,
    /// The BIF to call: `get_status` | `get_status_pid` | `get_state` |
    /// `suspend` | `resume` | `no_debug` | `terminate` | `change_code`.
    bif: String,
    /// BIF-specific arg: `-` when unused; a Reason atom for `terminate`;
    /// `Module|OldVsn|Extra` for `change_code`.
    call_args: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct SysEntry {
    /// Human-readable scenario label.
    description: String,
    /// Setup ops driven on the peer (mirrors input, for provenance).
    setup_ops: String,
    /// The BIF that was called.
    bif: String,
    /// The call_args passed (for provenance and test reconstruction).
    call_args: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &SysInput) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        input.description, input.setup_ops, input.bif, input.call_args
    )
}

fn parse_line(input: &SysInput, line: &str) -> Result<SysEntry, String> {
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
    Ok(SysEntry {
        description: input.description.clone(),
        setup_ops: input.setup_ops.clone(),
        bif: input.bif.clone(),
        call_args: input.call_args.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-sys differential oracle by driving
/// `oracles/sys/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25).
pub fn gen_sys_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<SysInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<SysEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# sys_oracle.toml -- committed differential oracle for\n\
         # erly-sys's BIF decoders (get_status, get_state, suspend, resume,\n\
         # no_debug, terminate, change_code).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-sys-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/sys/probe.erl\n\
         # Inputs:  crates/xtask/oracles/sys/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   setup_ops    -- ops applied before the call (suspend, log_on)\n\
         #   bif          -- BIF called\n\
         #   call_args    -- BIF arg (Reason atom, Module|OldVsn|Extra, or '-')\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n\
         #\n\
         # log/2 and statistics/2 are deferred (write+read fixture\n\
         # orchestration not yet in the xtask oracle framework).\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} sys oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SysInput;

    #[test]
    fn sys_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    setup_ops = \"\"\n\
                    bif = \"get_status\"\n\
                    call_args = \"-\"\n\
                    typo = 1\n";
        let result: Result<SysInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "SysInput must reject unknown field");
    }
}
