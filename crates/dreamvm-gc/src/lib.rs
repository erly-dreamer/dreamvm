//! `dreamvm-gc` -- generational copying GC, stop-the-world, per-process.
//!
//! # What this crate is
//!
//! The per-process garbage collector for DREAM. Implements BEAM-default
//! generational copying collection: new terms land in the *young generation*;
//! survivors are promoted to the *old generation* on minor GC; a major (full)
//! GC collects both. Collection is stop-the-world for the individual process
//! (not the VM) -- other processes continue on other scheduler threads.
//!
//! # Algorithm
//!
//! BEAM uses a copying collector that moves live terms from the young
//! generation to the old generation by rewriting in-heap pointers (the
//! "copy + forward" idiom). DREAM v0.2 terms (`dreamvm_term::Term`) are
//! Rust-owned trees (`Vec`, `Box`) rather than flat word-addressed heap
//! cells, so no pointer-forwarding is needed: promoting a live term is
//! a `Clone` + `Drop` of the source. The post-GC invariant is identical
//! to BEAM's -- live terms survive in old-gen, dead terms are freed -- and
//! the BEAM-observable behaviour (output of `garbage_collect/0`, heap sizes
//! reported by `process_info`) is unchanged.
//!
//! # BEAM-default constants (OTP source)
//!
//! - Initial heap: 233 words (`erl_vm.h:66`, `H_DEFAULT_SIZE`).
//! - Growth: OTP's precomputed `heap_sizes[]` table (`erl_gc.c:265-291`)
//!   -- Fibonacci+1 for the low entries, then 20% growth. DREAM ports the
//!   exact 138-entry 64-bit table and the `erts_next_heap_size` search so
//!   the `process_info`-observable heap sizes match C BEAM rather than the
//!   old flat 1.5x approximation.
//! - Max minor GCs before forced major: `u16::MAX` (`erl_init.c:839`).
//!
//! # Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4). No higher-layer deps.
//! Sans-io per ADR 0002.
//!
//! # Scope doc
//!
//! `docs/crates/dreamvm-gc.md`.

/// C4 copying-collector -- the Cheney copying scan (`evacuate`,
/// `cheney_collect`) over the `Region` bump arena. UNSAFE, behind
/// `unsafe-arena`, Miri-gated, ISOLATED (NOT wired to the live GC -- that is the
/// S3b flip). This is the crate's unsafe collector kernel;
/// `ProcessHeap::young_arena` is the separate audited allocation boundary. The
/// `Region` / `Slab` / `ConsPtr` bump-allocation substrate lives in
/// `dreamvm_term::arena_kernel` (layer 4; S3b component 1). See
/// `docs/design/c4-copying-collector.md` (S2 / S3b).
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
// `Region` and the type-erased deref query live in `dreamvm_term::arena_kernel`
// (S3b component 1: moved down so layer-4 `cons_alloc` can bump the arena). Re-
// exported here so `dreamvm-gc` remains the GC-facing surface for both.
#[cfg(feature = "unsafe-arena")]
pub use dreamvm_term::arena_kernel::{Region, region_is_empty_via_ptr};
pub use heap::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, ProcessHeap, heap_sizes_slice,
    next_bin_vheap_size,
};

/// Context-OUT: clear the calling scheduler thread's `current_arena` (C4 S3a).
///
/// The scheduler calls this when it swaps a process off its slot, after the
/// dispatcher returns, so a `Term::cons` outside any process slot (BIF setup,
/// loader literals, the test harness) sees no arena -- the no-arena `Box`-RAII
/// fallback the design (section 5) specifies for S3b. Paired with
/// [`ProcessHeap::install_arena`] on context-IN.
///
/// Feature-agnostic for callers: with `unsafe-arena` OFF this is a no-op, so the
/// scheduler wiring is unconditional. Inert until the S3b flip in either case.
#[inline]
pub fn exit_arena() {
    #[cfg(feature = "unsafe-arena")]
    dreamvm_term::clear_current_arena();
    // K3 alloc-pressure: drop the young soft cap when the process leaves its
    // slot so a `Term::cons` outside any slot cannot trip the pressure flag.
    // Feature-agnostic: under the snapshot build `set_young_alloc_cap` is never
    // armed, so this clear is a cheap no-op-shaped reset.
    dreamvm_term::clear_young_alloc_cap();
}

/// Arm the running process's young-generation allocation-pressure soft cap for
/// the upcoming slot (K3 alloc-pressure). The scheduler calls this at
/// context-IN with [`ProcessHeap::young_limit`]; the arena `cons_alloc` path
/// then counts in-slot cons allocations and trips [`young_alloc_pressure`] once
/// the count reaches the cap, so a heavily-allocating process forces an early
/// yield and the slot-boundary GC bounds its young gen mid-slot -- the DREAM
/// analogue of C BEAM's GC-on-heap-overflow at `test_heap`/`HAlloc`.
///
/// Feature-agnostic for callers: under the default snapshot collector cons does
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
/// and should yield so the slot-boundary GC bounds its young gen (K3
/// alloc-pressure). Polled by the interpreter's reduction-boundary yield check.
#[inline]
pub fn young_alloc_pressure() -> bool {
    dreamvm_term::young_alloc_pressure()
}
pub use hook::{ForceCloseResourceDropHook, ResourceDropHook};
pub use node_accounting::GcAccounting;
pub use rootset::Rootset;
pub use stats::{GcStats, gc_cost};
