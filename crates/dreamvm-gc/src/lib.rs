//! DREAM's synchronous, per-process generational garbage collector.
//!
//! Each process owns a [`ProcessHeap`] with young and old generations. Minor
//! collection promotes live young data to old space; major collection compacts
//! both generations into fresh young space and discards old space. A collection
//! pauses only its owning process.
//!
//! [`Rootset`] contains mutable term slots because the `unsafe-arena` collector
//! relocates cons cells and rewrites every live pointer. Without that feature,
//! the same public heap API uses safe `Vec<Term>` snapshots as its reference
//! implementation. The `dreamvm` facade enables the arena collector by
//! default; this crate leaves the feature disabled when used directly.
//!
//! # BEAM-default constants (OTP source)
//!
//! - Initial heap: 233 words (`erl_vm.h::H_DEFAULT_SIZE`).
//! - Growth: the pinned 64-bit OTP heap-size table and
//!   `erl_gc.c::erts_next_heap_size` search.
//! - Max minor GCs before a forced major: `u16::MAX`
//!   (`erl_init.c::erts_max_gen_gcs`).
//!
//! # Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4). No higher-layer deps.
//! Sans-io per ADR 0002.
//!
//! # Scope doc
//!
//! `docs/crates/dreamvm-gc.md`.

/// Cheney evacuation, pointer rewriting, and reclamation for the live
/// `unsafe-arena` collector. Region allocation lives in
/// `dreamvm_term::arena_kernel`; this module owns collection over the regions.
#[cfg(feature = "unsafe-arena")]
#[allow(unsafe_code)]
pub mod collector;
mod heap;
mod hook;
mod node_accounting;
mod rootset;
mod stats;

#[cfg(feature = "unsafe-arena")]
pub use collector::{cheney_collect, evacuate};
// Region allocation lives in dreamvm-term so term construction does not create
// an upward dependency on this crate. Re-export it through the GC surface.
#[cfg(feature = "unsafe-arena")]
pub use dreamvm_term::arena_kernel::{Region, region_is_empty_via_ptr};
pub use heap::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, ProcessHeap, heap_sizes_slice,
    next_bin_vheap_size,
};

/// Clear the calling scheduler thread's current process arena.
///
/// The scheduler calls this when it swaps a process off its slot, after the
/// dispatcher returns, so a `Term::cons` outside any process slot uses
/// heap-independent storage. Paired with
/// [`ProcessHeap::install_arena`] on context-IN.
///
/// Feature-agnostic for callers: with `unsafe-arena` OFF this is a no-op, so the
/// scheduler wiring is unconditional.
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

/// Arm the running process's young-generation allocation-pressure soft cap for
/// the upcoming slot. The scheduler calls this at
/// context-IN with [`ProcessHeap::young_limit`]; the arena `cons_alloc` path
/// then counts in-slot cons allocations and trips [`young_alloc_pressure`] once
/// the count reaches the cap, so a heavily-allocating process forces an early
/// yield and the slot-boundary GC bounds its young gen mid-slot -- the DREAM
/// analogue of C BEAM's GC-on-heap-overflow at `test_heap`/`HAlloc`.
///
/// Feature-agnostic for callers: without `unsafe-arena`, cons does
/// not bump the arena, so the counter is never advanced and the trip never
/// fires -- the young gen is already bounded there (it is populated only from
/// the rootset snapshot at each slot boundary, then immediately collected). The
/// cap therefore has teeth only under the `unsafe-arena` copying collector,
/// where cons allocation grows the young region unbounded mid-slot.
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
