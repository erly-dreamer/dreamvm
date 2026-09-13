//! Per-process heap management and generational garbage collection for DREAM.
//!
//! Collect a process's young generation to reclaim short-lived terms and
//! promote survivors, or run a full sweep to compact both generations into one
//! fresh young heap. Each process owns a [`ProcessHeap`]; a collection pauses
//! only that process while sibling processes and scheduler threads keep
//! running. The crate performs no I/O and has no async-runtime dependency.
//!
//! Most application authors do not use this crate directly. The `dreamvm`
//! runtime drives collection through the scheduler and gathers roots at each
//! collection point; application code uses the `dreamvm-native` facade.
//! `dreamvm-gc` is for runtime integrations that own exact process roots and a
//! scheduler collection boundary.
//!
//! # Example
//!
//! A minor collection promotes live terms out of the young generation. With
//! the snapshot model (the default build) the call needs no live VM:
//!
//! ```no_run
//! use dreamvm_gc::ProcessHeap;
//! use dreamvm_term::Term;
//!
//! let mut heap = ProcessHeap::new();
//! let keep = Term::cons(Term::from(42_i64), Term::nil());
//! heap.alloc(keep.clone());
//! heap.alloc(Term::from(1.0_f64));
//!
//! let roots = vec![keep];
//! let stats = heap.gc_minor(&roots, None);
//! assert_eq!(stats.young_kept, 2);
//! assert_eq!(stats.young_dropped, 2);
//! ```
//!
//! The arena collector (the `unsafe-arena` feature, enabled by the `dreamvm`
//! runtime) evacuates reachable cons cells from per-process bump regions and
//! rewrites roots in place. Runtime code feeds it a [`Rootset`] of mutable
//! slots rather than cloned values, so relocated pointers are visible to the
//! process without a second copy.
//!
//! # Background
//!
//! DREAM mirrors OTP's per-process generational collector. Each process owns a
//! young and an old generation. Allocation lands in young; a minor collection
//! promotes survivors to old; a major collection compacts both generations into
//! fresh young space and discards old space; hibernate runs a major collection
//! and then shrinks the heap to its minimum footprint. Collection runs
//! synchronously in the process's scheduler slot, so it is stop-the-world for
//! that one process only. Heap sizing follows OTP's pinned 64-bit growth table:
//! a 233-word initial heap (`H_DEFAULT_SIZE`), Fibonacci-plus growth through
//! `erts_next_heap_size`, and `u16::MAX` minor collections before a forced
//! major sweep.
//!
//! # Main entry points
//!
//! - [`ProcessHeap`]: per-process young and old generations, with minor,
//!   major, and hibernate collection methods.
//! - [`Rootset`]: the complete set of mutable term slots a collection traces
//!   from.
//! - [`GcStats`] and [`gc_cost`]: per-pass and VM-aggregate collection
//!   accounting.
//! - [`ResourceDropHook`] and [`ForceCloseResourceDropHook`]: resource cleanup
//!   at collection time.
//! - [`heap_sizes_slice`], [`next_bin_vheap_size`], and
//!   [`next_bin_vheap_size_with_floor`]: OTP's heap-size growth table and
//!   binary-vheap rounding.
//!
//! # Related crates
//!
//! `dreamvm-term` provides the [`Term`](dreamvm_term::Term) representation,
//! region allocator, and arena kernel that this crate collects. The `dreamvm`
//! runtime wires [`ProcessHeap`] into the scheduler; `dreamvm-native` exposes
//! the resulting process model to applications.
//!
//! # Runtime stance and limitations
//!
//! Sans-I/O and runtime-neutral: the crate takes terms and yields collection
//! results with no socket, scheduler, or async-runtime dependency.
//!
//! The `unsafe-arena` feature compiles the live Cheney collector over
//! per-process bump regions; without it, a safe snapshot model backs the same
//! API for focused tests and feature-matrix builds. The audited unsafe code is
//! confined to the arena and collection boundary.
//!
//! `term-heap-kernel-migration` selects the proof-only authority boundary for
//! the private execution word over the safe backend. `term-major-density-packet`
//! depends on it and exposes one doc-hidden module for its example consumer.
//! `test-observability` exposes caller-thread reset/take operations for exact
//! collection counters. None of these changes production collector policy, and
//! all three are off by default.
//!
//! This crate does not own atom lifetime, cross-process message copying,
//! VM-level resource caps, concurrent or incremental collection, or JIT stack
//! maps.

// ADR 0009 section 4: a build without the unsafe feature forbids unsafe code
// outright, so no future item-level `#[allow(unsafe_code)]` can open a hole in
// the default build. Cargo cannot make a `[lints]` entry conditional on a
// feature, so `Cargo.toml` carries the audited-kernel `deny` and this attribute
// tightens it back to `forbid` wherever the arena is not compiled.
#![cfg_attr(not(feature = "unsafe-arena"), forbid(unsafe_code))]

#[cfg(feature = "unsafe-arena")]
#[allow(unsafe_code)]
mod collector;
#[cfg(all(
    test,
    feature = "term-heap-kernel-migration",
    target_pointer_width = "64"
))]
mod execution_word_proof;
mod heap;
mod hook;
#[cfg(feature = "term-major-density-packet")]
#[doc(hidden)]
pub mod migration_major_packet;
mod node_accounting;
#[cfg(feature = "test-observability")]
mod observability;
mod rootset;
mod stats;

// Region allocation lives in dreamvm-term so term construction does not create
// an upward dependency on this crate. Re-export it through the GC surface.
#[cfg(feature = "unsafe-arena")]
pub use dreamvm_term::arena_kernel::{Region, region_is_empty_via_ptr};
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[doc(hidden)]
pub use heap::test_arm_process_region_term_build_retirement_incident;
pub use heap::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, ProcessHeap, ProcessHeapObservation,
    heap_sizes_slice, next_bin_vheap_size, next_bin_vheap_size_with_floor,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use heap::{
    OffVmOwnedTermBuildFailure, OffVmRecoverableOwnedTermBuildFailure, OwnedTermFanout,
    OwnedTermFanoutIntoIter, ProcessBuiltTerm, ProcessBuiltTermCohort, ProcessBuiltTermCohortIter,
    ProcessBuiltTupleProjectionRejection, ProcessDetachedIoReplyShape,
    ProcessDetachedMessageRootBatch, ProcessDetachedTermBuildFailure,
    ProcessDetachedTermDetachFailure, ProcessOwnedTermCohortDetachFailure,
    ProcessOwnedTermCohortDetachProgress, ProcessOwnedTermCohortDetachSession,
    ProcessOwnedTermDetachFailure, ProcessOwnedTermFanoutDetachFailure,
    ProcessOwnedTupleElementDetachFailure, ProcessRecoverableOwnedTermBuildFailure,
    ProcessRecoverableOwnedTermInstallFailure, ProcessRegionCollectionFailure,
    ProcessRegionFragmentInstallCommit, ProcessRegionFragmentInstallPreparationFailure,
    ProcessRegionFragmentInstaller, ProcessRegionMapUpdatePointCommit,
    ProcessRegionMapUpdatePointFailure, ProcessRegionMapUpdateSemanticRootFailure,
    ProcessRegionModuleLiteralBatchInstallCommit,
    ProcessRegionModuleLiteralBatchInstallPreparationFailure,
    ProcessRegionModuleLiteralBatchInstaller, ProcessRegionModuleLiteralTermBuildCommit,
    ProcessRegionModuleLiteralTermBuildInstaller,
    ProcessRegionModuleLiteralTermBuildPreparationFailure,
    ProcessRegionOwnedTermCohortInstallCommit,
    ProcessRegionOwnedTermCohortInstallPreparationFailure, ProcessRegionOwnedTermCohortInstaller,
    ProcessRegionOwnedTermImportBatchInstallPreparationFailure,
    ProcessRegionOwnedTermImportBatchInstaller, ProcessRegionOwnedTermInstallPreparationFailure,
    ProcessRegionOwnedTermInstaller, ProcessRegionOwnedTermTermBuildInstaller,
    ProcessRegionOwnedTermTermBuildPreparationFailure, ProcessRegionPersistentMapPairFailure,
    ProcessRegionPersistentMapSnapshotStep, ProcessRegionPostCollection,
    ProcessRegionRecoverableOwnedTermTermBuildInstaller, ProcessRegionRootAdmission,
    ProcessRegionRootlessTermBuildPreparationFailure, ProcessRegionTermBuildCommit,
    ProcessRegionTermBuildPreparationFailure, ProcessRegionTermBuilder,
    ProcessRegionWritableAppendCommit, ProcessRegionWritableAppendFailure,
    ProcessRegionWritableAppendInstaller, ProcessRegionWritableAppendPreparationFailure,
    ProcessRegionYieldingMapSnapshotPostCollection,
    ProcessRegionYieldingSemanticPairPostCollection, ProcessTermScope, RegionSetGcCommit,
    ReplacementOwnerExitFanoutFailure, ReplacementOwnerExitFanoutRejection,
    fanout_replacement_owner_exit_reason,
};

/// Restores process-arena and allocation-pressure thread-local state on drop.
///
/// Created by [`ProcessHeap::install_arena`]. The guard wraps the
/// `dreamvm-term` arena guard, so it is thread-bound, and carries a liveness
/// token so leaked and nested contexts fail closed instead of restoring a
/// reclaimed region.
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
/// This hidden runtime entry point is safe to cache only for native regions
/// whose admission rules exclude heap allocation.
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
#[cfg(feature = "test-observability")]
pub use observability::{GcObservationSnapshot, reset_gc_observation, take_gc_observation};
pub use rootset::Rootset;
pub use stats::{GcStats, gc_cost};
