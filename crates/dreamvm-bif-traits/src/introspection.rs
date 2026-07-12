//! Typed introspection reads: the Rust-facing twin of `process_info` /
//! `erlang:memory` (v0.8 E3).
//!
//! These are the value types the introspection twin projects in BOTH caller
//! contexts: an on-scheduler `Env` reads them directly from the `ProcessTable`
//! ([`Env::process_summary`](crate::Env::process_summary) /
//! [`Env::memory`](crate::Env::memory)), and an off-VM caller reads them over
//! the ADR-0015 `SubstrateQuery` authoritative-read channel (a stated
//! round-trip). They live HERE, in the layer-5 `Env` crate, because it is the
//! lowest crate both the on-scheduler surface (this crate) and the off-VM
//! surface (`dreamvm-node-substrate`) can name -- `dreamvm-process` (where the
//! data lives, and which populates these via `ProcessTable::process_summary` /
//! `memory_stats`) sits ABOVE this crate and cannot be its return type.
//!
//! Honesty posture (`08-observability.md`): every field is REAL VM-tracked
//! state. Rust-side (system-heap) state is explicitly NOT included -- that lives
//! in `dreamvm:native_info`, honestly labelled. Nothing here is fabricated.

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
    /// VM-tracked heap words (young + old). Rust-side state is NOT included --
    /// that number lives in `dreamvm:native_info`, honestly labelled (the same
    /// SCOPED rule `process_info(P, memory)` follows on a native pid).
    pub heap_words: usize,
    /// Cumulative reductions consumed.
    pub reductions: u64,
    /// The spawn MFA (`process_info(P, initial_call)`), or `None` for a process
    /// with no recorded spawn MFA (the root/init process).
    pub initial_call: Option<(Atom, Atom, u32)>,
    /// Whether the process traps exits (`process_info(P, trap_exit)`).
    pub trap_exit: bool,
}

/// Node-wide, process-tier memory aggregates -- the `erlang:memory()`-shaped
/// read of the introspection twin, scoped to what the `ProcessTable` tracks
/// honestly. Broader allocator breakdowns (ETS / atom / binary carriers) are
/// deliberately out: DREAM has no `alloc_util` framework to attribute them
/// (the same posture `erlang:system_info(info)` takes), so reporting them would
/// be a fabrication.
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
