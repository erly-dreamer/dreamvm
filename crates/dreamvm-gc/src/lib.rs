//! Per-process heap management and garbage collection for DREAM.
//!
//! Each process owns a [`ProcessHeap`] with young and old generations. Minor
//! collection promotes live young data to old space; major collection compacts
//! both generations into fresh young space and discards old space. A collection
//! pauses only its owning process.
//!
//! Runtime integration uses [`Rootset`], whose mutable slots let the arena
//! collector rewrite relocated pointers. The `dreamvm` facade enables that
//! collector by default. Building this crate without `unsafe-arena` selects a
//! safe snapshot model used by focused tests and feature-matrix builds.
//!
//! [`ProcessHeap`] documents the collection entry points. Applications should
//! use the `dreamvm` facade rather than manage process heaps directly.
//!
//! # OTP defaults
//!
//! - Initial heap: 233 words (`erl_vm.h::H_DEFAULT_SIZE`).
//! - Growth: the pinned 64-bit OTP heap-size table and
//!   `erl_gc.c::erts_next_heap_size` search.
//! - Max minor GCs before a forced major: `u16::MAX`
//!   (`erl_init.c::erts_max_gen_gcs`).

#[cfg(feature = "unsafe-arena")]
#[allow(unsafe_code)]
mod collector;
mod heap;
mod hook;
mod node_accounting;
mod rootset;
mod stats;

// Region allocation lives in dreamvm-term so term construction does not create
// an upward dependency on this crate. Re-export it through the GC surface.
#[cfg(feature = "unsafe-arena")]
pub use dreamvm_term::arena_kernel::{Region, region_is_empty_via_ptr};
pub use heap::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, ProcessHeap, heap_sizes_slice,
    next_bin_vheap_size,
};

/// Clear the calling thread's current process arena.
///
/// The scheduler calls this when it swaps a process off its slot, after the
/// dispatcher returns, so a `Term::cons` outside a process slot uses
/// heap-independent storage. Paired with
/// [`ProcessHeap::install_arena`] on context-IN.
///
/// Without `unsafe-arena` this only resets allocation-pressure bookkeeping.
#[inline]
pub fn exit_arena() {
    #[cfg(feature = "unsafe-arena")]
    dreamvm_term::clear_current_arena();
    // Drop the young soft cap when the process leaves its
    // slot so a `Term::cons` outside any slot cannot trip the pressure flag.
    // Feature-agnostic: under the snapshot build `set_young_alloc_cap` is never
    // armed, so this clear is a cheap no-op-shaped reset.
    dreamvm_term::clear_young_alloc_cap();
}

/// Arm the current process's young-generation allocation-pressure soft cap.
///
/// The scheduler calls this when a process enters a slot. Arena cons allocation
/// trips [`young_alloc_pressure`] at the cap so the interpreter can yield and
/// let the scheduler collect at the slot boundary.
///
/// Without `unsafe-arena`, cons allocation does not advance this counter and
/// the pressure flag remains clear.
#[inline]
pub fn arm_alloc_pressure_cap(young_limit: usize) {
    dreamvm_term::set_young_alloc_cap(young_limit);
}

/// Whether the running process crossed its young-generation soft cap mid-slot
/// and should yield so the slot-boundary GC bounds its young generation.
/// Polled by the interpreter's reduction-boundary yield check.
#[inline]
pub fn young_alloc_pressure() -> bool {
    dreamvm_term::young_alloc_pressure()
}
pub use hook::{ForceCloseResourceDropHook, ResourceDropHook};
pub use node_accounting::GcAccounting;
pub use rootset::Rootset;
pub use stats::{GcStats, gc_cost};
