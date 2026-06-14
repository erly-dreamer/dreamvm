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
/// S3b flip). The single `#[allow(unsafe_code)]` module in this crate. The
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
pub use heap::{DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, ProcessHeap};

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
}
pub use hook::{ForceCloseResourceDropHook, ResourceDropHook};
pub use node_accounting::{record_gc, totals as gc_totals};
pub use rootset::Rootset;
pub use stats::{GcStats, gc_cost};
