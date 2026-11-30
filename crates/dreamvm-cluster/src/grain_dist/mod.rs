//! Distributed Virtual Actor ("Grain") arbiter ring, 1-RTT failover residence probe,
//! majority-quorum `lease_ttl` read/write fencing, `Availability` minority branch
//! reconciliation, cache hints, and live handoff that streams a grain's state in
//! chunks of at most
//! [`MAX_TELEPORT_CHUNK_BYTES`](crate::grain_dist::MAX_TELEPORT_CHUNK_BYTES) of state data
//! each.
//!
//! Compiles with `#![forbid(unsafe_code)]` and zero `.beam` loader or interpreter
//! dependencies so pure-Rust actor clusters (`dreamvm` with
//! `features = ["actors", "cluster", "grains"]`) run distributed grains natively.

#![forbid(unsafe_code)]

pub mod cluster_arbiter;
pub mod protocol;
pub mod ring;

pub use cluster_arbiter::{
    ClusterGrainCoordinator, CompletedHandoffOutput, FailoverResolveOutcome, TargetHandoffSession,
    TurnExecutionMode,
};
pub use protocol::{
    ClusterGrainResidence, GrainCacheHint, GrainProbeReq, GrainProbeResp, GrainWireMessage,
    HandoffFrame, LeaseHeartbeatAck, LeaseHeartbeatReq, MAX_TELEPORT_CHUNK_BYTES,
    ReassembledTeleportState, TeleportReassembler, frame_live_handoff,
};
pub use ring::{
    ConsistentHashRing, RingMember, VNODES_PER_MEMBER, compute_membership_digest,
    deterministic_view_epoch,
};
