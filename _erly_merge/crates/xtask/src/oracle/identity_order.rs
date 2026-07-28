//! PID and port ordering oracle for `erly-symbols`.

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_command, write_oracle_file, xtask_dir,
};

const PROBE_REL: &str = "oracles/identity-order/probe.erl";
const ORACLE_REL: &str = "../erly-symbols/tests/fixtures/identity_order_oracle.toml";

#[derive(Serialize)]
struct IdentityOrderEntry {
    description: String,
    kind: String,
    left: String,
    right: String,
    ordering: String,
}

fn parse_line(line: &str) -> Result<IdentityOrderEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() != 5 {
        return Err(format!(
            "identity-order probe line has {} fields, expected 5: {line:?}",
            parts.len()
        ));
    }
    if !matches!(parts[0], "pid" | "port") {
        return Err(format!(
            "unknown identity kind in probe output: {:?}",
            parts[0]
        ));
    }
    if !matches!(parts[4], "lt" | "eq" | "gt") {
        return Err(format!("unknown ordering in probe output: {:?}", parts[4]));
    }
    Ok(IdentityOrderEntry {
        kind: parts[0].to_string(),
        description: parts[1].to_string(),
        left: parts[2].to_string(),
        right: parts[3].to_string(),
        ordering: parts[4].to_string(),
    })
}

/// Regenerate the committed OTP oracle for PID and port ordering.
pub fn gen_identity_order_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);
    let release = otp_release()?;

    let mut command = mise_exec_for_canonical("escript")?;
    command.arg(&probe);
    let stdout = run_command(&mut command, "identity-order probe")?;
    let entries = stdout
        .lines()
        .filter(|line| !line.is_empty())
        .map(parse_line)
        .collect::<Result<Vec<_>, _>>()?;
    if entries.is_empty() {
        return Err("identity-order probe produced no entries".to_string());
    }

    let header = format!(
        "# identity_order_oracle.toml -- committed differential oracle for\n\
         # erly_symbols PID and port ordering.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-identity-order-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/identity-order/probe.erl\n\
         #\n\
         # `left` and `right` carry node,id,serial,creation for pids and\n\
         # node,id,creation for ports.\n",
    );
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote identity-order oracle to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_line;

    #[test]
    fn parse_line_rejects_unknown_kind_and_ordering() {
        assert!(parse_line("ref\tdesc\ta\tb\tlt").is_err());
        assert!(parse_line("pid\tdesc\ta\tb\tbefore").is_err());
    }
}
