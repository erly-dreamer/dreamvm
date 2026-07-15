//! Typed process and memory snapshots for Rust callers.
//!
//! [`Env::process_summary`](crate::Env::process_summary) and
//! [`Env::memory`](crate::Env::memory) read them from a running process.
//! Off-VM handles expose the same values through a scheduler round trip. The
//! memory totals cover VM-managed process state; they do not include Rust heap
//! allocations.

use erly_symbols::{Atom, Pid};

/// A typed, point-in-time summary of a process's BEAM-visible state -- the
/// `process_info`-shaped read of the introspection twin.
///
/// A cross-process read of this is scheduler-owned state (OTP itself traps for
/// `process_info` on another process), so the off-VM form is a stated
/// `SubstrateQuery` round-trip, never a racy raw read.
#[derive(Debug, Clone)]
pub struct ProcessSummary {
    /// The process identifier this summary describes.
    pub pid: Pid,
    /// The process's registered name, or `None` if unregistered.
    pub registered_name: Option<Atom>,
    /// The lifecycle status atom name (`"waiting"` / `"runnable"` /
    /// `"running"` / `"created"` / `"trap_waiting"` / ...). A `&'static str`
    /// rather than an enum because the status enum lives in `dreamvm-process`,
    /// above this crate.
    pub status: &'static str,
    /// The current mailbox depth (`process_info(P, message_queue_len)`).
    pub message_queue_len: usize,
    /// Messages admitted to the process but not yet received by its body.
    ///
    /// For a BEAM or fiber process this is the mailbox plus cross-scheduler
    /// staging. For an async, thread, or hosted process it also includes work
    /// already forwarded into the native execution-home bridge.
    pub pending_message_count: usize,
    /// Process signals admitted but not yet folded or handled.
    pub pending_signal_count: usize,
    /// Effective pending-message limit, or `None` when unbounded.
    pub pending_message_limit: Option<u64>,
    /// Effective pending-signal limit, or `None` when unbounded.
    pub pending_signal_limit: Option<u64>,
    /// VM-tracked heap words (young + old).
    ///
    /// This does not include Rust heap allocations owned by a native process.
    pub heap_words: usize,
    /// Cumulative reductions consumed.
    pub reductions: u64,
    /// The spawn MFA (`process_info(P, initial_call)`), or `None` for a process
    /// with no recorded spawn MFA (the root/init process).
    pub initial_call: Option<(Atom, Atom, u32)>,
    /// Whether the process traps exits (`process_info(P, trap_exit)`).
    pub trap_exit: bool,
}

/// Node-wide memory aggregates for VM-managed process state.
///
/// These values do not include ETS tables, the atom table, binary carriers, or
/// Rust heap allocations. DREAM does not currently attribute those allocations
/// per VM.
#[derive(Debug, Clone, Copy)]
pub struct MemoryStats {
    /// The number of live processes.
    pub process_count: usize,
    /// The summed VM-tracked heap words (young + old) across all live
    /// processes -- the process-tier analogue of `erlang:memory(processes)`.
    pub total_heap_words: usize,
    /// The summed mailbox depth across all live processes.
    pub total_message_queue_len: usize,
}
