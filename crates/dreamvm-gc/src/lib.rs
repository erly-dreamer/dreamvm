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

/// Restores process-arena and allocation-pressure thread-local state on drop.
///
/// Created by the unsafe arena collector's `ProcessHeap::install_arena` seam.
/// The guard is thread-bound by its term-layer arena guard. Heap teardown also
/// carries a liveness token so leaked and nested contexts fail closed instead
/// of restoring a reclaimed region.
#[cfg(feature = "unsafe-arena")]
#[must_use = "dropping the guard ends the installed process-arena scope"]
pub struct ProcessArenaGuard {
    _arena: dreamvm_term::CurrentArenaGuard,
}

#[cfg(feature = "unsafe-arena")]
impl ProcessArenaGuard {
    pub(crate) fn new(arena: dreamvm_term::CurrentArenaGuard) -> Self {
        Self { _arena: arena }
    }
}

/// Clear the calling thread's young-generation allocation-pressure state.
///
/// Arena context-out is owned by the guard returned from the arena collector's
/// `ProcessHeap::install_arena`, which restores the previous cap together with
/// the previous arena.
/// This function remains available for focused pressure-trigger tests and for
/// callers that arm the mechanism without installing a process arena.
#[inline]
pub fn clear_alloc_pressure_cap() {
    dreamvm_term::clear_young_alloc_cap();
}

/// Arm the current process's young-generation allocation-pressure soft cap.
///
/// Arena context-in installs the initial cap. The scheduler calls this again
/// after a collection changes the current heap's occupancy or limit. Arena cons
/// allocation trips [`young_alloc_pressure`] past the cap so the interpreter
/// can yield and let the scheduler collect at the slot boundary. `occupied`
/// seeds the current physical word count for the arena collector or the
/// reference snapshot count for the safe collector.
#[inline]
pub fn arm_alloc_pressure_cap(young_limit: usize, occupied: usize) {
    dreamvm_term::set_young_alloc_cap(young_limit, occupied);
}

/// Publish the running process's logical BEAM-stack occupancy.
///
/// The Rust representation keeps Y registers and return frames outside the
/// process heap, while OTP budgets them against the same heap/stack block.
/// Stack-mutating instructions call this so heap checks preserve that logical
/// contract without changing the physical representation.
#[inline]
pub fn set_stack_words(words: usize) {
    dreamvm_term::set_young_stack_words(words);
}

/// Return the logical BEAM-stack occupancy installed for this process slot.
#[inline]
pub fn stack_words() -> usize {
    dreamvm_term::young_stack_words()
}

/// Return the native stack words that fit at the current heap occupancy.
///
/// This hidden runtime seam is safe to cache only for native regions whose
/// admission rules exclude heap allocation.
#[doc(hidden)]
#[inline]
pub fn young_native_stack_limit() -> usize {
    dreamvm_term::young_native_stack_limit()
}

/// Guard word between the logical heap and stack in OTP's optimized layout.
pub const STACK_HEAP_RESERVED_WORDS: usize = dreamvm_term::STACK_HEAP_RESERVED_WORDS;

/// Whether the running process crossed its young-generation soft cap mid-slot
/// and should yield so the slot-boundary GC bounds its young generation.
/// Polled by the interpreter's reduction-boundary yield check.
#[inline]
pub fn young_alloc_pressure() -> bool {
    dreamvm_term::young_alloc_pressure()
}

/// Ask whether the running process's young generation can fit `words` more
/// BEAM heap words at the current instruction boundary.
///
/// A failed request raises allocation pressure and carries the requested size
/// to the scheduler, which collects and grows the heap before execution
/// continues. Outside a scheduled process arena the request is a no-op and
/// returns `true`.
#[inline]
pub fn request_young_capacity(words: usize) -> bool {
    dreamvm_term::request_young_capacity(words)
}

/// Consume the heap reservation that caused the running process to yield.
///
/// This is the scheduler half of [`request_young_capacity`]. Ordinary
/// allocation pressure returns `None` because it carries no future request.
#[inline]
pub fn take_young_capacity_request() -> Option<usize> {
    dreamvm_term::take_young_capacity_request()
}
pub use hook::{ForceCloseResourceDropHook, ResourceDropHook};
pub use node_accounting::GcAccounting;
pub use rootset::Rootset;
pub use stats::{GcStats, gc_cost};
