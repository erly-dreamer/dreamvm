//! app_runtime oracle (erly-app-runtime BIF codec vs the real OTP
//!                     `application` module)
//!
//! The probe (`oracles/app-runtime/probe.erl`) starts one real OTP peer
//! node via the `peer` module. Before running the query scenarios it loads
//! a synthetic `oracle_app` application via `application:load/1` with a
//! known inline AppSpec so that `get_all_key`, `get_key`, and
//! `get_all_env` return controlled, stable values. The mutation scenarios
//! that follow drive the real `sasl` application (part of every standard
//! OTP distribution, not auto-started by a bare `peer` boot) through an
//! explicit load -> start -> stop -> unload -> reload lifecycle -- see the
//! state-machine comment at the top of probe.erl.
//!
//! For each scenario the probe:
//!
//!   1. Invokes the declared BIF via `rpc:call(PeerNode, ...)`, capturing
//!      the raw reply with its exception-wrapping intact.
//!   2. Emits one TSV line:
//!      `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-app-runtime/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` / `parse_mutation_reply` / `parse_ok_reply` /
//! `parse_ensure_all_started_reply` decoder, and asserts typed results
//! against the scenario's declared inputs.
//!

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/app-runtime/probe.erl";
const INPUTS_REL: &str = "oracles/app-runtime/inputs.toml";
const ORACLE_REL: &str = "../erly-app-runtime/tests/fixtures/app_runtime_oracle.toml";

/// One curated app-runtime scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppRuntimeInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// BIF to call (see probe.erl for the full list).
    bif: String,
    /// Atom arg for the BIF, or `-` when unused.
    call_arg: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct AppRuntimeEntry {
    /// Human-readable scenario label.
    description: String,
    /// The BIF that was called (mirrors input, for provenance).
    bif: String,
    /// The call_arg passed (for provenance and test reconstruction).
    call_arg: String,
    /// `term_to_binary` hex of the raw `rpc:call` reply.
    reply_hex: String,
}

fn input_to_tsv(input: &AppRuntimeInput) -> String {
    format!("{}\t{}\t{}", input.description, input.bif, input.call_arg)
}

fn parse_line(input: &AppRuntimeInput, line: &str) -> Result<AppRuntimeEntry, String> {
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
    Ok(AppRuntimeEntry {
        description: input.description.clone(),
        bif: input.bif.clone(),
        call_arg: input.call_arg.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-app-runtime differential oracle by driving
/// `oracles/app-runtime/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25).
pub fn gen_app_runtime_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<AppRuntimeInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<AppRuntimeEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# app_runtime_oracle.toml -- committed differential oracle for\n\
         # erly-app-runtime's BIF codec: the query decoders (which_applications,\n\
         # loaded_applications, get_all_env, get_all_key, get_application, get_key)\n\
         # and the mutation decoders (load, unload, start, ensure_started, stop,\n\
         # ensure_all_started, permit, set_env, unset_env).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-app-runtime-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/app-runtime/probe.erl\n\
         # Inputs:  crates/xtask/oracles/app-runtime/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   bif          -- BIF called\n\
         #   call_arg     -- BIF arg (app/module atom or '-')\n\
         #   reply_hex    -- term_to_binary hex of the raw rpc:call reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} app_runtime oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::AppRuntimeInput;

    #[test]
    fn app_runtime_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    bif = \"which_applications\"\n\
                    call_arg = \"-\"\n\
                    typo = 1\n";
        let result: Result<AppRuntimeInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "AppRuntimeInput must reject unknown field");
    }
}
