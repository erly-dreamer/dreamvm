//! net_kernel oracle (erly-net-kernel BIF decoders vs the real OTP
//!                    `net_kernel` module)
//!
//! Covers the four query BIF decoders (`nodename`, `get_state`,
//! `get_net_ticktime`, `allowed`), the pid-argument query BIF decoder
//! (`dflag_unicode_io`), and the two mutation BIF decoders
//! (`set_net_ticktime`, `allow`).
//!
//! The probe (`oracles/net-kernel/probe.erl`) starts two OTP peers:
//!
//!   - `DistPeer`   -- fully distributed, long names (-name, 127.0.0.1);
//!     BIF calls via `rpc:call/4`. (The probe controller must use longnames
//!     to reach the distributed peer; shortnames peers are unreachable in
//!     this configuration.)
//!   - `NodistPeer` -- non-distributed (no -name/-sname); net_kernel is not
//!     running; gen_server-backed BIFs return the `ignored` sentinel; calls
//!     via `peer:call/4`. (`dflag_unicode_io/1` is a C BIF, not
//!     gen_server-backed, so it returns `true` for a peer-local pid here.)
//!
//! For each scenario the probe:
//!
//!   1. Optionally sets up peer state (e.g. calls `net_kernel:allow/1`
//!      for the `allowed_restricted` extra, or fetches a peer-local pid
//!      for `dflag_unicode_io`).
//!   2. Builds the BIF's argument list from `(bif, extra)` (see
//!      `build_args/2` in the probe) and invokes it on the declared peer,
//!      capturing the raw reply -- the exact wire shape the
//!      erly-net-kernel decoders will see.
//!   3. Emits one TSV line: `<description>\t<reply_hex>`
//!
//! The Rust oracle test (`crates/erly-net-kernel/tests/oracle.rs`) decodes
//! the captured `reply_hex` bytes with erly-etf, feeds them through the
//! matching `parse_*_reply` decoder, and asserts the typed result against
//! the scenario's declared shape.
//!
//! Design note: assertions are against typed invariants rather than exact
//! byte values. The `get_state` reply contains the peer node name (environment-
//! specific); the test verifies SHAPE (which StartedKind, which NameDomain,
//! whether name is Some/None) rather than pinning the exact atom value.
//!

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, mise_exec, render_body, run_probe, write_oracle_file, xtask_dir};

const PROBE_REL: &str = "oracles/net-kernel/probe.erl";
const INPUTS_REL: &str = "oracles/net-kernel/inputs.toml";
const ORACLE_REL: &str = "../erly-net-kernel/tests/fixtures/net_kernel_oracle.toml";

/// One curated net_kernel oracle scenario.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NetKernelInput {
    /// Human-readable scenario label, echoed back by the probe.
    description: String,
    /// The BIF to call: `nodename` | `get_state` | `get_net_ticktime` |
    /// `allowed` | `dflag_unicode_io` | `set_net_ticktime` | `allow`.
    bif: String,
    /// Which peer to call against: `dist_peer` | `nodist_peer`.
    peer: String,
    /// Extra setup / argument descriptor: `allowed_restricted` |
    /// `"T:TP"` (set_net_ticktime seconds:transition_period) | `invalid`
    /// (allow) | `-`.
    extra: String,
}

/// One committed oracle entry.
#[derive(Serialize, Deserialize)]
struct NetKernelEntry {
    /// Human-readable scenario label.
    description: String,
    /// The BIF that was called (mirrors input, for provenance).
    bif: String,
    /// Which peer was used (mirrors input, for provenance).
    peer: String,
    /// Extra field (mirrors input, for provenance).
    extra: String,
    /// `term_to_binary` hex of the raw reply.
    reply_hex: String,
}

fn input_to_tsv(input: &NetKernelInput) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        input.description, input.bif, input.peer, input.extra
    )
}

fn parse_line(input: &NetKernelInput, line: &str) -> Result<NetKernelEntry, String> {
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
    Ok(NetKernelEntry {
        description: input.description.clone(),
        bif: input.bif.clone(),
        peer: input.peer.clone(),
        extra: input.extra.clone(),
        reply_hex: parts[1].to_string(),
    })
}

/// Regenerate the erly-net-kernel differential oracle by driving
/// `oracles/net-kernel/probe.erl` against the pinned OTP via `mise exec`.
///
/// Requires the `mise.toml`-pinned OTP installed (`mise install`), a
/// reachable `epmd` (the probe launches a daemon), and the `peer` module
/// (available since OTP 25).
pub fn gen_net_kernel_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let probe = dir.join(PROBE_REL);
    let output = dir.join(ORACLE_REL);

    let inputs: Vec<NetKernelInput> = load_inputs(&dir.join(INPUTS_REL))?;
    let stdin_lines: Vec<String> = inputs.iter().map(input_to_tsv).collect();

    let matrix = crate::otp_matrix::load()?;
    let vsn = matrix.canonical.erlang.clone();

    let mut probe_cmd = mise_exec(&vsn, "escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<NetKernelEntry> = inputs
        .iter()
        .zip(&lines)
        .map(|(input, line)| parse_line(input, line))
        .collect::<Result<_, _>>()?;

    let header = format!(
        "# net_kernel_oracle.toml -- committed differential oracle for\n\
         # erly-net-kernel's BIF decoders\n\
         # (parse_nodename_reply / parse_get_state_reply /\n\
         #  parse_get_net_ticktime_reply / parse_allowed_reply /\n\
         #  parse_dflag_unicode_io_reply / parse_set_net_ticktime_reply /\n\
         #  parse_allow_reply).\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-net-kernel-oracle\n\
         #\n\
         # OTP (mise-pinned canonical): {vsn}\n\
         # Probe:   crates/xtask/oracles/net-kernel/probe.erl\n\
         # Inputs:  crates/xtask/oracles/net-kernel/inputs.toml\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description  -- scenario label\n\
         #   bif          -- probe BIF type\n\
         #   peer         -- probe peer type\n\
         #   extra        -- scenario-specific setup or '-'\n\
         #   reply_hex    -- term_to_binary hex of the raw reply\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} net-kernel oracle entries to {} (OTP {vsn})",
        output.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::NetKernelInput;

    #[test]
    fn net_kernel_input_rejects_unknown_field() {
        let toml = "description = \"t\"\n\
                    bif = \"nodename\"\n\
                    peer = \"sname_peer\"\n\
                    extra = \"-\"\n\
                    typo = 1\n";
        let result: Result<NetKernelInput, _> = toml::from_str(toml);
        assert!(result.is_err(), "NetKernelInput must reject unknown field");
    }
}
