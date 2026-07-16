//! persistent_term oracle (erly-persistent-term BIF decoders vs the real OTP
//!                          `persistent_term` module)
//!
//! The probe (`oracles/persistent-term/probe.erl`) starts one real OTP peer
//! node via the `peer` module. For each scenario the probe:
//!
//!   1. Erases all persistent_term state on the peer (iterate `get/0`, then
//!      `erase/1` each key) so scenarios are fully isolated.
//!   2. Captures baseline counts (get/0 length + info/0 count/memory) BEFORE
//!      the scenario's setup ops -- these are OTP-internal terms that are
//!      present on every fresh node.
//!   3. Applies the declared `put:KEY:VALUE` setup ops via rpc:call.
//!   4. Invokes the declared BIF via rpc:call, capturing the raw reply.
//!   5. Emits one TSV line: `description\treply_hex\tbaseline_count`
//!      `\tbaseline_info_count\tbaseline_info_memory`.
//!
//! The Rust oracle test (`crates/erly-persistent-term/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` decoder, and asserts the typed result against the
//! scenario's declared setup ops + call_args. Baseline counts let the test
//! assert the absolute `get/0` result length and `info.count` without being
//! tripped up by OTP-internal terms.
//!

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/persistent-term/probe.erl";
const INPUTS_REL: &str = "oracles/persistent-term/inputs.toml";
const ORACLE_REL: &str = "../erly-persistent-term/tests/fixtures/persistent_term_oracle.toml";

/// One curated persistent_term scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistentTermInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// `;`-separated `put:KEY:VALUE` ops applied before the BIF call; VALUE
    /// is an integer if parseable, otherwise an atom. Empty string = no ops.
    setup_ops: String,
    /// The BIF to call: `get_all` | `get` | `get_default` | `info` | `put` |
    /// `erase`.
    bif: String,
    /// BIF-specific: for `get` / `erase`: KEY; for `get_default` / `put`:
    /// KEY|VALUE; for `get_all` / `info`: unused placeholder `-`.
    call_args: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct PersistentTermEntry {
    /// Human-readable scenario label.
    description: String,
    /// The setup_ops driven on the peer (mirrors input, for provenance).
    setup_ops: String,
    /// The BIF that was called.
    bif: String,
    /// The call_args passed (for provenance and test reconstruction).
    call_args: String,
    /// `term_to_binary` hex of the raw rpc:call reply.
    reply_hex: String,
    /// Number of entries from `get/0` BEFORE the scenario's setup ops.
    /// OTP-internal terms are always present; this lets the Rust test subtract
    /// them when asserting the total result length.
    baseline_count: u64,
    /// `#{count}` from `info/0` BEFORE setup ops.
    baseline_info_count: u64,
    /// `#{memory}` from `info/0` BEFORE setup ops.
    baseline_info_memory: u64,
}

fn input_to_tsv(input: &PersistentTermInput) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        input.description, input.setup_ops, input.bif, input.call_args
    )
}

fn parse_line(input: &PersistentTermInput, line: &str) -> Result<PersistentTermEntry, String> {
    let parts: Vec<&str> = line.splitn(5, '\t').collect();
    if parts.len() < 5 {
        return Err(format!(
            "malformed probe output for {:?}: expected 5 tab-separated fields, \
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
    let baseline_count: u64 = parts[2]
        .parse()
        .map_err(|e| format!("parsing baseline_count for {:?}: {e}", input.description))?;
    let baseline_info_count: u64 = parts[3].parse().map_err(|e| {
        format!(
            "parsing baseline_info_count for {:?}: {e}",
            input.description
        )
    })?;
    let baseline_info_memory: u64 = parts[4].parse().map_err(|e| {
        format!(
            "parsing baseline_info_memory for {:?}: {e}",
            input.description
        )
    })?;
    Ok(PersistentTermEntry {
        description: input.description.clone(),
        setup_ops: input.setup_ops.clone(),
        bif: input.bif.clone(),
        call_args: input.call_args.clone(),
        reply_hex: parts[1].to_string(),
        baseline_count,
        baseline_info_count,
        baseline_info_memory,
    })
}

/// Regenerate the erly-persistent-term differential oracle by driving
/// `oracles/persistent-term/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), an
/// `epmd` reachable (the probe launches a daemon), and the `peer` module
/// (available since OTP 25).
pub fn gen_persistent_term_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<PersistentTermInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<PersistentTermEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# persistent_term_oracle.toml -- committed differential oracle for\n\
         # erly-persistent-term's BIF decoders (get/0, get/1, get/2, info/0,\n\
         # put/2, erase/1).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-persistent-term-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/persistent-term/probe.erl\n\
         # Inputs:  crates/xtask/oracles/persistent-term/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description          -- scenario label\n\
         #   setup_ops            -- 'put:KEY:VALUE;...' ops applied before the call\n\
         #   bif                  -- get_all | get | get_default | info | put | erase\n\
         #   call_args            -- KEY, KEY|DEFAULT, or '-' (unused)\n\
         #   reply_hex            -- term_to_binary hex of the raw rpc:call reply\n\
         #   baseline_count       -- get/0 result length BEFORE setup ops\n\
         #   baseline_info_count  -- info/0 count BEFORE setup ops\n\
         #   baseline_info_memory -- info/0 memory BEFORE setup ops\n\
         #\n\
         # baseline_* let the Rust test subtract OTP-internal persistent terms\n\
         # when asserting absolute get/0 result length and info/0 count.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} persistent-term oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::PersistentTermInput;

    #[test]
    fn persistent_term_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    setup_ops = \"\"\n\
                    bif = \"get_all\"\n\
                    call_args = \"-\"\n\
                    typo = 1\n";
        let result: Result<PersistentTermInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "PersistentTermInput must reject unknown field"
        );
    }
}
