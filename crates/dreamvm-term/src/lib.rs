//! `dreamvm-term`: the foundational data model for DREAM.
//!
//! # What this crate is
//!
//! Defines `Term` -- the universal value currency across every
//! BEAM-facing surface in DREAM (BIFs, interpreter, mailbox,
//! distribution) -- and the in-VM identity wrappers (`AtomIndex`,
//! `Pid`, `Ref`, `Port`, `NodeName`) that appear inside `Term`'s
//! `Repr` variants, plus `BifRef` (an IR operand handle; NOT a
//! `Repr` variant -- see `bif_ref` module).
//!
//! # What this crate owns
//!
//! - The `Term(Repr)` newtype and the `Repr` enum.
//! - In-VM identity wrappers that carry DREAM's packed layout while
//!   delegating identity semantics to `erly-symbols` (per ADR 0004).
//! - `PartialEq` / `Eq` / `PartialOrd` / `Ord` / `Hash` on `Term`
//!   matching BEAM's term ordering.
//! - Conversion helpers (`From`/`Into`) between `Term`, `Repr`, and
//!   the underlying identity types.
//!
//! # What this crate does not own
//!
//! - Atom interning and table management (`dreamvm-atom-table`).
//! - Exception machinery (`dreamvm-error`).
//! - BIF dispatch table population (`dreamvm-bif-erlang` and family).
//! - ETF encode / decode (`erly-etf`).
//! - The GC binary heap (refc / sub-binary) layout. `Repr::Binary` is
//!   byte-granular here; the bit-level heap-binary rework lives with the
//!   GC binary work (see the scope doc's Deferred section).
//!
//! # Layer
//!
//! Layer 4 (foundation). No DREAM crate dependencies; depends only on
//! the workspace `erly-symbols`, `num-bigint`, `num-traits`, and `imbl`
//! crates. Pure data + algorithms; no async, no I/O.
//!
//! # BEAM term ordering
//!
//! `PartialOrd` / `Ord` on `Term` implement BEAM's total ordering:
//!
//! ```text
//! number < atom < ref < fun < port < pid < tuple < map < nil < list < binary
//! ```
//!
//! Resources rank with refs. See `term::term_rank` for the full mapping.

/// C4 copying-collector S1/S3a -- the copy-into-arena seam (`Arena` +
/// `Term::copy_into`) and the scheduler arena seam (the type-erased
/// `current_arena` thread-local + `set_current_arena`/`clear_current_arena`,
/// the context-IN/OUT hooks the scheduler calls). SAFE, RAII-era; `copy_into`
/// is behaviourally `clone` and the arena pointer is INERT (`cons_alloc` does
/// not consult it) until the S3b ownership flip. See
/// `docs/design/c4-copying-collector.md` (S1, S3a).
mod arena;
/// C4 copying-collector S2 -- the raw-cons primitives (`ConsPtr`, the
/// `TAG_MOVED` forwarding mark, the region-private `Slab`) the Cheney copying
/// kernel in `dreamvm-gc` is built on. The third audited
/// `#[allow(unsafe_code)]` module; compiled only under `unsafe-arena`, default
/// OFF, ISOLATED (not wired to the live GC -- that is S3). See
/// `docs/design/c4-copying-collector.md` (S2).
#[cfg(feature = "unsafe-arena")]
#[allow(unsafe_code)]
pub mod arena_kernel;
mod atom_index;
/// The process-global, immortal, monotonic atom registry -- the load-bearing
/// prerequisite for immediate atoms (task #40 step-b, ADR 0013 section 1.3). It
/// lives in `dreamvm-term` (layer 4), not `dreamvm-atom-table` (layer 5, above
/// it), so `Term`'s parameterless `Eq`/`Ord`/`Hash`/`Display` trait impls can
/// reach it to recover an atom's string / collation key from an immediate word.
/// See the module docs for the canonicality / immortality / stable-address
/// invariants that make immediate atoms sound.
pub mod atom_registry;
mod bif_ref;
pub mod binary_builder;
pub mod bit_binary;
mod cached_atom;
/// C4 cons-cell slab pool (ADR 0013 follow-on, the ADR-0009 perf gate). The
/// second audited `#[allow(unsafe_code)]` module; it is the DEFAULT cons path,
/// compiled unless the `safe-cons-box` opt-out reverts to the `Box` path. See
/// `docs/design/c4-cons-arena.md`.
#[cfg(all(not(feature = "safe-cons-box"), not(feature = "unsafe-arena")))]
#[allow(unsafe_code)]
mod cons_pool;
mod float_fmt;
mod identity;
mod magic;
pub mod match_context;
pub mod node_index;
mod off_heap;
mod repr_view;
pub mod resource;
#[allow(unsafe_code)]
mod tagged;
mod term;

/// The fixnum (small-integer) tag scheme, exposed for the JIT
/// (`dreamvm-jit-cranelift`) to emit inline fixnum guards + native arithmetic that
/// MUST stay bit-identical to the kernel's `tagged::small_encode`/`small_decode`.
/// One owner: these re-export the kernel constants so the JIT never hardcodes the
/// layout (ADR 0013). A word `w` is a fixnum iff `w & TAG_MASK == SMALL_TAG`; its
/// value is `(w as i64) >> TAG_SHIFT` (arithmetic shift, sign-extends); a value
/// `n` in `[FIXNUM_MIN, FIXNUM_MAX]` boxes as `((n as u64) << TAG_SHIFT) | SMALL_TAG`
/// (a value outside that range must promote to a heap bignum).
pub mod fixnum {
    /// Highest primary tag that owns heap payload (`boxed` = 0, `cons` = 1).
    /// A valid term with `word & TAG_MASK > HEAP_TAG_MAX` is immediate and can
    /// be word-copied without running clone/drop machinery.
    pub const HEAP_TAG_MAX: u64 = crate::tagged::TAG_CONS;
    /// The empty-list immediate word, exposed for JIT Y-stack cleanup stores.
    pub const NIL_WORD: u64 = crate::tagged::NIL_WORD;
    /// A word is a fixnum iff `word & TAG_MASK == SMALL_TAG`.
    pub const SMALL_TAG: u64 = crate::tagged::TAG_SMALL;
    /// Mask selecting the primary tag.
    pub const TAG_MASK: u64 = crate::tagged::TAG_MASK;
    /// Shift between a fixnum's value and its tagged word.
    pub const TAG_SHIFT: u32 = crate::tagged::TAG_BITS;
    /// Inclusive lower bound of the fixnum value range (`-2^60`).
    pub const FIXNUM_MIN: i64 = crate::tagged::SMALL_MIN;
    /// Inclusive upper bound of the fixnum value range (`2^60 - 1`).
    pub const FIXNUM_MAX: i64 = crate::tagged::SMALL_MAX;
}

pub use arena::{
    Arena, OffHeapScope, clear_current_arena, clear_young_alloc_cap, current_arena_ptr,
    set_current_arena, set_young_alloc_cap, young_alloc_pressure,
};
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub use arena::{
    FREED_OWNER, addr_foreign_owner, clear_freeing_owner, leak_poison_enabled, record_freed_range,
    record_owner_ranges, set_freeing_owner,
};
pub use atom_index::AtomIndex;
pub use atom_registry::{AtomEntry, AtomRegistry};
pub use bif_ref::{BifRef, BifResolver};
pub use binary_builder::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
pub use bit_binary::BitBinary;
pub use float_fmt::{format_float, format_float_scientific};
pub use identity::{NodeName, Pid, Port, Ref, next_ref_counter, ref_counter_words};
pub use magic::MagicPayload;
pub use match_context::{BinaryMatchContext, BitExtractError, FieldFlags};
pub use node_index::{LOCAL_NODE_INDEX, NodeIndexTable, PackedWord, RefKey, channel_no};
pub use off_heap::OffHeapTerm;
pub use repr_view::{ReprOwned, ReprView, ReprViewMut};
pub use resource::{ErasedResource, ResourceRef};
/// arc A: wrap the construction of any SHARED-cross-thread term (module literals,
/// off-heap copies) so its boxes are atomically (`Arc`) refcounted, not `Rc`.
pub use tagged::with_shared_boxes;
pub use term::{FunClosure, FunKind, NativeRecord, SortedMap, Term, UNTABLED_GEN};
