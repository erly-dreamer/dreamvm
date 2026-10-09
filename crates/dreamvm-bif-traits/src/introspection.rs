//! Typed process and memory snapshots for Rust callers.
//!
//! Runtime query and resident process projections read them from the owning
//! scheduler or process state.
//! Off-VM handles expose the same values through a scheduler round trip. The
//! memory snapshot reports process counts and heap words, not allocator byte
//! totals. It excludes allocations outside the process heap.

use erly_symbols::{Atom, Pid};

/// A typed, point-in-time summary of a process's BEAM-visible state: the
/// `process_info`-shaped read of the introspection surface.
///
/// A cross-process read is scheduler-owned state (OTP itself traps for
/// `process_info` on another process), so the off-VM form is a scheduler
/// round-trip, never a racy raw read.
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
    /// Occupied words reported by the process heap at snapshot time.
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
/// This is a process-state diagnostic, not `erlang:memory/{0,1}` allocator
/// accounting. It does not include ETS tables, the atom table, external binary
/// backing, or other allocations outside the process heap.
#[derive(Debug, Clone, Copy)]
pub struct MemoryStats {
    /// The number of live processes.
    pub process_count: usize,
    /// The summed occupied process-heap words across all live processes.
    ///
    /// This measures occupied words rather than allocated bytes or capacity.
    pub total_heap_words: usize,
    /// The summed mailbox depth across all live processes.
    pub total_message_queue_len: usize,
}
