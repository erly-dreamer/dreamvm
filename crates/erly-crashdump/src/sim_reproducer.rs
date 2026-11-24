//! Versioned CBOR reproducer artifact (`.sim.cbor`) for deterministic simulation
//! counterexamples (`dreamvm test --sim --shrink` / `dreamvm test --sim --replay`).

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

/// Current CBOR schema version for `.sim.cbor` counterexample bundles.
pub const SIM_REPRODUCER_SCHEMA_VERSION: u32 = 1;

/// One fault event in a deterministic simulation schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimFaultEntry {
    /// Logical turn step at which this fault is injected (`0` = before turn 0).
    pub step: usize,
    /// Fault kind (`partition`, `asymmetric_partition`, `heal_network`, `reset_link`,
    /// `link_delay`, `drop_rate`, `fs_fault`, `advance_time`).
    pub kind: String,
    /// Primary node name or group (`node_a@sim`).
    #[serde(default)]
    pub node_a: String,
    /// Secondary node name or path (`node_b@sim` or `/var/lib/grains`).
    #[serde(default)]
    pub node_b: String,
    /// Scalar fault parameter (`delay_ms`, `drop_bps`, `advance_ms`, or `0`).
    #[serde(default)]
    pub param: u64,
    /// Optional detail string (`enospc`, `eio`, `eacces`, `corrupt_read`).
    #[serde(default)]
    pub detail: String,
}

/// Compact CBOR counterexample reproducer artifact (`.sim.cbor`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimCounterexampleArtifact {
    /// Schema version (`1`).
    pub schema_version: u32,
    /// Scenario or module:function identifier.
    pub scenario: String,
    /// Master 64-bit simulation seed.
    pub master_seed: u64,
    /// Ordered node names in the simulated cluster (`2..=16`).
    pub nodes: Vec<String>,
    /// Scheduler count per simulated node.
    pub schedulers_per_node: usize,
    /// Reduction budget per turn.
    pub reduction_budget: u32,
    /// Minimized turn horizon reproducing the failure.
    pub max_turns: usize,
    /// Coalesced burst length (`1` = finest per-turn interleaving, `> 1` = coalesced bursts).
    pub burst_turns: usize,
    /// Original injected fault count prior to `ddmin` shrinking.
    pub original_fault_count: usize,
    /// Minimized fault timeline (`ddmin` output).
    pub faults: Vec<SimFaultEntry>,
    /// Failure description or invariant violation fingerprint.
    pub failure_reason: String,
    /// Deterministic 64-bit execution trace digest of the shrunk run.
    pub trace_digest: u64,
    /// Number of scheduler context switches in the shrunk run.
    pub schedule_switches: usize,
    /// Virtual monotonic milliseconds elapsed at failure.
    pub virtual_ms: u64,
    /// Short human-readable causal trace steps leading to the failure.
    #[serde(default)]
    pub causal_steps: Vec<String>,
}

/// Canonical alias for [`SimCounterexampleArtifact`].
pub type SimReproducer = SimCounterexampleArtifact;

/// Encodes `artifact` as RFC 8949 CBOR onto `w`.
///
/// # Errors
///
/// Returns an error string if CBOR serialization fails.
pub fn write_sim_reproducer<W: Write>(
    artifact: &SimCounterexampleArtifact,
    w: W,
) -> Result<(), String> {
    ciborium::into_writer(artifact, w).map_err(|e| format!("sim CBOR encode failed: {e}"))
}

/// Decodes a [`SimCounterexampleArtifact`] from RFC 8949 CBOR reader `r`.
///
/// # Errors
///
/// Returns an error string if CBOR deserialization fails or `schema_version` is unsupported.
pub fn read_sim_reproducer<R: Read>(r: R) -> Result<SimCounterexampleArtifact, String> {
    let art: SimCounterexampleArtifact =
        ciborium::from_reader(r).map_err(|e| format!("sim CBOR decode failed: {e}"))?;
    if art.schema_version != SIM_REPRODUCER_SCHEMA_VERSION {
        return Err(format!(
            "unsupported .sim.cbor schema version {} (expected {})",
            art.schema_version, SIM_REPRODUCER_SCHEMA_VERSION
        ));
    }
    Ok(art)
}
