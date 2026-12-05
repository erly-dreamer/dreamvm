use std::time::Instant;

/// A lightweight snapshot of the most informative per-node health metrics.
///
/// The three counters (`process_count`, `memory_total`, `run_queue`) each
/// flag a distinct category of sick peer at a glance: a saturated process
/// table, runaway memory, or a wedged scheduler.
///
/// `at` is the local monotonic instant (`std::time::Instant`) at which the
/// data was captured; it is not a timestamp from the remote node. Use it to
/// order or age fingerprints locally; it is not comparable across hosts.
#[derive(Debug, Clone)]
pub struct HealthFingerprint {
    /// Total number of Erlang processes on the peer node.
    pub process_count: u64,
    /// Total memory in bytes on the peer node (`total` from
    /// `erlang:memory/0`).
    pub memory_total: u64,
    /// Global run-queue length (`erlang:statistics(run_queue)`).
    pub run_queue: u32,
    /// Local monotonic instant when this fingerprint was captured.
    pub at: Instant,
}
