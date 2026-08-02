//! io-lib oracle (erly-io-lib vs OTP io_lib:format/2 + io_lib:write/1)
//!
//! The probe runs each curated case through real OTP `io_lib:format/2`
//! (kind = "format") or `io_lib:write/1` (kind = "write") and emits two hex
//! blobs per case: the rendered output bytes, and the ETF encoding of the
//! argument terms. `format_chardata` cases capture the flattened output term
//! as ETF instead, preserving non-scalar integers. The Rust oracle test
//! decodes the args via `erly_etf`, renders them through the corresponding
//! erly-io-lib surface, and compares the result to committed OTP output.
//!
//! Emitting the args as ETF (rather than re-parsing the Erlang source on the
//! Rust side) keeps erly-io-lib dependency-free of any source parser: it
//! depends only on `erly-etf`, which decodes the committed hex.
//!

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const IO_LIB_PROBE_REL: &str = "oracles/io-lib/probe.erl";
const IO_LIB_INPUTS_REL: &str = "oracles/io-lib/inputs.toml";
const IO_LIB_ORACLE_REL: &str = "../erly-io-lib/tests/fixtures/io_lib_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IoLibInput {
    description: String,
    kind: String,
    format: String,
    args_source: String,
}

#[derive(Serialize)]
struct IoLibEntry {
    description: String,
    kind: String,
    format: String,
    output_hex: String,
    args_etf_hex: String,
}

fn parse_io_lib_line(input: &IoLibInput, line: &str) -> Result<IoLibEntry, String> {
    let (echo, rest) = line
        .split_once('\t')
        .ok_or_else(|| format!("probe output line missing tab: {line:?}"))?;
    if echo != input.description {
        return Err(format!(
            "description echo mismatch for {:?}: got {:?}",
            input.description, echo
        ));
    }
    if rest.starts_with("error:") {
        return Err(format!(
            "probe returned error for {:?} (format={:?}, args={:?}): {rest}",
            input.description, input.format, input.args_source
        ));
    }
    let (output_hex, args_etf_hex) = rest.split_once('\t').ok_or_else(|| {
        format!(
            "probe output for {:?} missing args-hex field: {rest:?}",
            input.description
        )
    })?;
    Ok(IoLibEntry {
        description: input.description.clone(),
        kind: input.kind.clone(),
        format: input.format.clone(),
        output_hex: output_hex.to_string(),
        args_etf_hex: args_etf_hex.to_string(),
    })
}

/// Regenerate the erly-io-lib differential oracle by driving
/// `oracles/io-lib/probe.erl` over the curated cases in
/// `oracles/io-lib/inputs.toml`.
///
/// Requires OTP (`escript`) on `PATH` (pinned via `mise.toml`).
pub fn gen_io_lib_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(IO_LIB_PROBE_REL);
    let output = dir.join(IO_LIB_ORACLE_REL);

    let inputs: Vec<IoLibInput> = load_inputs(&dir.join(IO_LIB_INPUTS_REL))?;

    // The probe expects `<desc>\t<kind>\t<format>\t<args_source>` per line.
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| {
            format!(
                "{}\t{}\t{}\t{}",
                i.description, i.kind, i.format, i.args_source
            )
        })
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<IoLibEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_io_lib_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# io_lib_oracle.toml -- committed differential oracle for erly-io-lib\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-io-lib-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/io-lib/probe.erl\n\
         # Inputs:      crates/xtask/oracles/io-lib/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description   -- human-readable label for the input case\n\
         #   kind          -- \"format\", \"format_chardata\", or \"write\"\n\
         #   format        -- the format string ('-' for write cases)\n\
         #   output_hex    -- rendered UTF-8, or chardata ETF for format_chardata\n\
         #   args_etf_hex  -- hex of term_to_binary(Args) (the exact Term values)\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} io-lib oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::IoLibInput;

    #[test]
    fn io_lib_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nkind = \"format\"\nformat = \"~w\"\nargs_source = \"[1]\"\ntypo = 1\n";
        let result: Result<IoLibInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "IoLibInput must reject unknown field");
    }
}
