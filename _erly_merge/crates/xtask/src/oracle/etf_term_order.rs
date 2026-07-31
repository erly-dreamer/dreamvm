//! ETF term-order oracle (erly-etf `compare_terms` vs OTP standard
//! term order via `<` / `>`).

use serde::{Deserialize, Serialize};

use super::shared::{
    load_inputs, mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file,
    xtask_dir,
};

const PROBE_REL: &str = "oracles/etf-term-order/probe.erl";
const INPUTS_REL: &str = "oracles/etf-term-order/inputs.toml";
const ORACLE_REL: &str = "../erly-etf/tests/fixtures/etf_term_order_oracle.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TermOrderInput {
    description: String,
    left: String,
    right: String,
}

#[derive(Serialize)]
struct TermOrderEntry {
    description: String,
    left: String,
    right: String,
    ordering: String,
}

fn parse_line(input: &TermOrderInput, line: &str) -> Result<TermOrderEntry, String> {
    let parts: Vec<&str> = line.splitn(3, '\t').collect();
    if parts.len() != 3 {
        return Err(format!("probe output line missing tabs: {line:?}"));
    }
    if parts[0] != input.left || parts[1] != input.right {
        return Err(format!(
            "probe output mismatch for {:?}: got ({:?}, {:?}), expected ({:?}, {:?})",
            input.description, parts[0], parts[1], input.left, input.right
        ));
    }
    let ordering = parts[2];
    if !matches!(ordering, "lt" | "eq" | "gt") {
        return Err(format!(
            "probe returned non-ordering for {:?} ({:?} vs {:?}): {ordering}",
            input.description, input.left, input.right
        ));
    }
    Ok(TermOrderEntry {
        description: input.description.clone(),
        left: input.left.clone(),
        right: input.right.clone(),
        ordering: ordering.to_string(),
    })
}

pub fn gen_etf_term_order_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<TermOrderInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs
        .iter()
        .map(|i| format!("{}\t{}", i.left, i.right))
        .collect();

    let release = otp_release()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<TermOrderEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;
    // Preserve input order so entries line up with the curated
    // progression in inputs.toml.

    let header = format!(
        "# etf_term_order_oracle.toml -- committed differential oracle for\n\
         # erly_etf::compare_terms (Erlang standard term order).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-etf-term-order-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/etf-term-order/probe.erl\n\
         # Inputs:      crates/xtask/oracles/etf-term-order/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- human-readable label for the term pair\n\
         #   left         -- Erlang source for the left term\n\
         #   right        -- Erlang source for the right term\n\
         #   ordering     -- OTP standard order of left vs right: lt | eq | gt\n\
         #\n\
         # `eq` is standard-order equality (neither `<` nor `>`), NOT `=:=`:\n\
         # an integer and a float of equal value compare `eq`.\n\
         #\n\
         # NOTE: Pid/Port/Reference/fun/native-record are absent -- not\n\
         # expressible as stable source; their ordering is covered by the\n\
         # in-crate unit tests in src/order.rs.\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {} term-order oracle entries to {} (OTP {release})",
        count,
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::TermOrderInput;

    #[test]
    fn term_order_input_rejects_unknown_field() {
        let toml = "description = \"t\"\nleft = \"1\"\nright = \"2\"\ntypo = 1\n";
        let result: Result<TermOrderInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "TermOrderInput must reject unknown field");
    }
}
