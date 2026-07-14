//! Pid-home routing for the multi-scheduler runtime (R1).
//!
//! This module is the scheduler-layer half of the H4 keystone (ADR 0014 /
//! `docs/design/multi-scheduler-runtime.md`). `ProcessTable` is per-scheduler:
//! scheduler A owns the `HashMap<ErlPid, Process>` for the processes *it* runs.
//! A send/signal targeting a pid owned by scheduler B cannot reach B's table
//! directly (`&mut self` single-owner). The mechanism is a per-scheduler MPSC
//! inbox carrying [`CrossSchedSignal`] values to the owning scheduler, drained
//! at slot boundaries (R2); a pid resolves to its home scheduler via
//! [`home_scheduler`].
//!
//! # What lives here vs in `dreamvm-resources`
//!
//! The routing *function* lives here because it resolves a pid to a
//! [`SchedulerId`] -- a scheduler-layer (L7) identity. The cross-scheduler
//! *payload* and its MPSC *transport* ([`CrossSchedSignal`], [`Channel`]) live
//! in `dreamvm-resources` (L5), the sans-io home of the analogous
//! `DistEvent`/`DistInbox` cross-thread primitives, and are re-exported here so
//! callers see one routing surface. That placement also keeps the transport
//! loom-buildable: `dreamvm-sched` transitively depends on `tokio::net`, which
//! is `#![cfg(not(loom))]`, so the sched crate cannot compile under
//! `--cfg loom`; `dreamvm-resources` has no tokio dependency, so the inbox loom
//! harness (#1) lives there. See `crates/dreamvm-resources/src/cross_sched.rs`.
//!
//! # What R1 lands (and what it does not)
//!
//! R1 is **pure additive plumbing, N=1 byte-identical**. It introduces
//! [`CrossSchedSignal`] (re-exported), [`Channel`] (re-exported), and
//! [`home_scheduler`]. At N=1 (today) the VM constructs exactly one scheduler
//! ([`SchedulerId::FIRST`]), so every route resolves to that scheduler. The
//! home-from-pid bit encoding and the migration override are *reserved* but not
//! used yet. R1 spawns **no threads** and adds **no work-stealing**: the
//! per-scheduler inbox wiring + slot-boundary drain is R2; the N>1 flip is R6.
//!
//! # Routing: which scheduler owns a pid?
//!
//! The design decides in favour of **home-encoded-at-spawn + a migration
//! override**: a pid spawned on scheduler `k` records `k` as its home (lock-free
//! fast path); on migration the stealing scheduler updates a shared
//! `dashmap`/sharded override `pid -> current_scheduler` (slow path). At N=1
//! neither mechanism has any work: there is one scheduler, no pid is ever
//! non-local, nothing migrates. [`home_scheduler`] therefore returns
//! [`SchedulerId::FIRST`] for every pid. The encoding + override land with the
//! threads that need them (R6). This mirrors OTP's proxy-process mechanism for a
//! process that has migrated run queues (`erts_set_runq_proc` + proxy,
//! `erl_process.c:6460`).

use dreamvm_term::Pid;

use crate::SchedulerId;

// Re-export the cross-scheduler payload + transport from their layer-5 home so
// callers reach the whole routing surface through `dreamvm_sched::routing`.
pub use dreamvm_resources::cross_sched::{
    Channel, CrossSchedSignal, IntrospectItems, IntrospectReply, MigratePayload, MigrationOverride,
    MigrationPayload, Receiver, Sender, StagedToken,
};

/// Resolve a pid to the [`SchedulerId`] of the scheduler that owns it.
///
/// This is the pid-home routing function (multi-scheduler R1). A caller compares
/// the result against its own [`Scheduler::scheduler_id`] to decide the fast
/// path (self-owned -> direct `self.kernel.table.send`) vs the slow path
/// (cross-scheduler -> enqueue a [`CrossSchedSignal`] onto the owner's inbox,
/// wired in R2).
///
/// # N=1 behaviour
///
/// The VM constructs exactly one scheduler today ([`SchedulerId::FIRST`]). Every
/// pid is therefore owned by that scheduler, and this function returns
/// `SchedulerId::FIRST` for every input. Combined with the caller's
/// `id == home` check, **every route resolves to "self" and stays on the
/// existing direct-send fast path** -- the N=1 suite is byte-identical.
///
/// # The reserved encoding + override (R6)
///
/// When N>1 lands (R6), the home is read from the pid's serial/creation bits
/// stamped at spawn (the lock-free fast path), with a shared sharded override
/// (`dashmap<ErlPid, SchedulerId>`) consulted only after a migration moved the
/// process off its spawn scheduler. Neither exists yet because neither has any
/// work to do at N=1: there is no second scheduler and nothing migrates.
/// Threading the home bits is a `dreamvm-process` pid-layout change reserved for
/// R6; the override is added when work-stealing (R3/R6) can migrate a process.
///
/// [`Scheduler::scheduler_id`]: crate::Scheduler::scheduler_id
#[inline]
pub fn home_scheduler(_pid: &Pid) -> SchedulerId {
    // N=1: one scheduler, every pid is local. The home-from-pid encoding and the
    // migration override are reserved for R6 (see the module + fn docs).
    SchedulerId::FIRST
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    #[test]
    fn home_scheduler_is_first_at_n1() {
        // At N=1 every pid routes to the single scheduler.
        assert_eq!(home_scheduler(&test_pid(1)), SchedulerId::FIRST);
        assert_eq!(home_scheduler(&test_pid(999)), SchedulerId::FIRST);
    }
}
