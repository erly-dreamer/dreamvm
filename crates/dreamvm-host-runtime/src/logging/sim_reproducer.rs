#![forbid(unsafe_code)]
//! Versioned CBOR reproducer artifact (`.sim.cbor`) for deterministic simulation
//! counterexamples (`dreamvm test --sim --shrink` / `dreamvm test --sim --replay`).

pub use erly_crashdump::sim_reproducer::{
    SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, SimFaultEntry, SimReproducer,
    read_sim_reproducer, write_sim_reproducer,
};
