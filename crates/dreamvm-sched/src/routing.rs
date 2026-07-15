//! Cross-scheduler messages and transport.
//!
//! Each scheduler owns its resident processes and may only mutate them on its
//! own thread. [`SchedulerSet`](crate::SchedulerSet) therefore installs a
//! residency-aware resolver and an outbox on every process table. An operation
//! for a sibling-owned process becomes a [`CrossSchedSignal`], and the owning
//! scheduler applies it when it drains its inbox.
//!
//! The payload and generic channel live in `dreamvm-resources`, where the
//! transport can be tested under loom without pulling in the scheduler's Tokio
//! dependencies. They are re-exported here as part of the scheduler-facing
//! routing surface. The actual pid-to-residency policy belongs to
//! [`SchedulerSet`](crate::SchedulerSet) and the VM's migration override; there
//! is no context-free global home function.

// Re-export the cross-scheduler payload + transport from their layer-5 home so
// callers reach the whole routing surface through `dreamvm_sched::routing`.
pub use dreamvm_resources::cross_sched::{
    Channel, CrossSchedSignal, IntrospectItems, IntrospectReply, MigratePayload, MigrationOverride,
    MigrationPayload, Receiver, Sender, StagedToken,
};
