//! vm.args oracle (erly-config `parse_vm_args` vs the real OTP
//!                  `init:get_arguments/0` parse of an `-args_file`).
//!
//! The probe (`oracles/vm-args/probe.erl`) takes each curated vm.args
//! fixture, writes it to a temp file, and boots a child OTP node with
//! `erl -args_file <file> -boot start_clean -noshell`, capturing that
//! child's `init:get_arguments/0` -- OTP's authoritative parse of the
//! args-file flags. This is the boot path that actually consumes the
//! file, so it is the canonical reference.
//!
//! For each fixture the probe:
//!
//!   1. Reads one TSV line: `<description>\t<base64(content)>`.
//!   2. Boots the child node over the decoded fixture.
//!   3. Emits one TSV line: `<description>\t<reply_hex>` where
//!      `reply_hex` is `term_to_binary(init:get_arguments())` in hex.
//!
//! The Rust oracle test (`crates/erly-config/tests/oracle.rs`) decodes
//! the captured `reply_hex` via erly-etf, projects it to the
//! init-visible `(name, [args])` flag list, and asserts that
//! `parse_vm_args` over the same fixture recovers those flags faithfully
//! (leading `-` stripped, args grouped, source order preserved). The
//! `content` is committed alongside so the test re-parses the exact
//! bytes OTP saw.
//!
//! See ADR 0008 for the oracle discipline.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/vm-args/probe.erl";
const INPUTS_REL: &str = "oracles/vm-args/inputs.toml";
const ORACLE_REL: &str = "../erly-config/tests/fixtures/vm_args_oracle.toml";

/// One curated vm.args oracle scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VmArgsInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// The literal vm.args file content.
    content: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct VmArgsEntry {
    /// Human-readable scenario label.
    description: String,
    /// The literal vm.args content the test re-parses (provenance +
    /// the exact bytes OTP saw).
    content: String,
    /// `term_to_binary` hex of the child node's `init:get_arguments()`.
    reply_hex: String,
}

fn input_to_tsv(input: &VmArgsInput) -> String {
    let b64 = BASE64.encode(input.content.as_bytes());
    format!("{}\t{}", input.description, b64)
}

fn parse_line(input: &VmArgsInput, line: &str) -> Result<VmArgsEntry, String> {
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
    Ok(VmArgsEntry {
        description: input.description.clone(),
        content: input.content.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-config vm.args differential oracle by driving
/// `oracles/vm-args/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`). Each
/// fixture boots a child `erl -args_file <file>` and captures
/// `init:get_arguments/0`. See ADR 0008.
pub fn gen_vm_args_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<VmArgsInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<VmArgsEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# vm_args_oracle.toml -- committed differential oracle for\n\
         # erly-config's vm.args parser (`parse_vm_args`).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-vm-args-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/vm-args/probe.erl\n\
         # Inputs:  crates/xtask/oracles/vm-args/inputs.toml\n\
         #\n\
         # Each entry's reply_hex is term_to_binary(init:get_arguments())\n\
         # captured from a child `erl -args_file <fixture>` boot -- OTP's\n\
         # authoritative parse of the args-file flags. The test compares\n\
         # parse_vm_args(content) against the init-visible flag subset.\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   content      -- the literal vm.args bytes the test re-parses\n\
         #   reply_hex    -- term_to_binary hex of init:get_arguments()\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} vm-args oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::VmArgsInput;

    #[test]
    fn vm_args_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    content = \"-name n@h\"\n\
                    typo = 1\n";
        let result: Result<VmArgsInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "VmArgsInput must reject unknown field");
    }
}
