//! The tagged-`u64` unsafe kernel -- narrow-`Term` N3 step 4 (ADR 0013).
//!
//! # What this is
//!
//! `Term` is a single `u64`. Heap payloads are `Box`-allocated (>= 8-byte
//! aligned), so the low 3 bits are a primary tag. This module is the ONLY
//! place in the workspace permitted `unsafe`: every tag/untag/deref/alloc/
//! dealloc primitive lives here behind a safe wrapper, with a `# Safety`
//! contract on each `unsafe fn`. `term.rs` and every downstream crate call
//! only the safe facade (`classify` / `word_of_*` / the alloc/dealloc/ref
//! helpers) and never write `unsafe`.
//!
//! The workspace default is `#![forbid(unsafe_code)]`; `dreamvm-term` relaxes
//! to `#![deny(unsafe_code)]` and re-allows exactly this module via
//! `#[allow(unsafe_code)] mod tagged;` in `lib.rs` (ADR 0013 section 4).
//!
//! # The bit layout (as built)
//!
//! | tag `[2:0]` | name        | bits `[63:3]`                                |
//! |-------------|-------------|----------------------------------------------|
//! | `0b000`     | **boxed**   | `*const Boxed` (tag masked off); every heap   |
//! |             |             | payload variant, see [`Boxed`].               |
//! | `0b001`     | **cons**    | `*const ConsCell` (tag masked off).           |
//! | `0b010`     | **small int** | sign-extended `i61` in `[63:3]`.            |
//! | `0b011`     | **atom**    | process-wide canonical atom registry index. |
//! | `0b110`     | **special** | `nil` / `non_value` via a subtag in `[5:3]`. |
//! | other       | reserved    | `0b100`/`0b101` are unused; `0b111` marks a moved cons during GC. |
//!
//! ## Immediate atoms (`0b011`); pid/port/ref stay boxed (documented)
//!
//! ADR 0013 section 1 reserved `0b011` for an atom immediate. An atom word is
//! `(canonical_registry_index << 3) | TAG_ATOM`
//! -- the packed word carries only the process-global [`crate::atom_registry`]
//! index, and the canonical `erly_symbols::Atom` (`Arc<str>`, ADR 0004) is
//! recovered by `resolve`-ing that index in [`view`] / [`view_mut`] /
//! [`into_owned`] and the parameterless `Term` trait impls. The registry is what
//! makes this sound:
//!
//! - **Canonical index -> canonical `Eq`.** Every atom `Term` routes its index
//!   through `atom_registry::intern_atom`, so index-equality `<=>` name-equality
//!   (OTP `am_X == am_Y`). Two distinct atoms get distinct indices -- the
//!   golden-oracle `"a"` vs `"b"` collision that blocked an index-only immediate
//!   is gone (they no longer both pack index 0).
//! - **Immortal + stable-address.** Registry entries are `Box::leak`ed, so
//!   `resolve(index)` returns a `&'static AtomIndex` the projection can hand out
//!   as `ReprView::Atom(&'a AtomIndex)` with zero downstream churn (Wall 1).
//! - **No refcount / no drop glue.** An atom clone is a word copy, drop is a
//!   no-op, and the untabled-boxed-atom arc-A UAF class is gone (no boxed atom
//!   to race).
//!
//! Pid, port, and ref values stay **boxed**. Their parameterless
//! `Eq`/`Ord`/`Hash`/`Display` implementations need the canonical node atom and
//! creation directly; DREAM has no active packed representation that can
//! recover those values without VM context. See ADR 0013 for the representation
//! decision and its implementation notes.
//!
//! # Provenance discipline (the subtlest correctness risk)
//!
//! Pointers round-trip through the `u64` word, so the kernel uses STRICT /
//! EXPOSED provenance, never an int-to-ptr cast:
//! - [`ptr::map_addr`](https://doc.rust-lang.org/std/primitive.pointer.html#method.map_addr)
//!   to OR the tag into the address (provenance-preserving),
//! - `expose_provenance()` at allocation,
//! - `core::ptr::with_exposed_provenance_mut(addr)` to recover.
//!
//! `with_addr` (non-exposed) is unavailable at the recovery site: `box_ptr`
//! has no live ancestor pointer to copy provenance from -- the address came
//! out of a `u64` register, not from the allocating pointer. Exposed
//! provenance is the only sound round-trip. `cargo +nightly miri test -p
//! dreamvm-term` validates this (no provenance-losing cast, no UAF in the
//! cons/box dealloc paths, the `mem::forget` ownership dance in the iterative
//! Drop).

use num_bigint::BigInt as NumBigInt;

use crate::binary_data::BinaryData;
use crate::bit_binary::BitBinary;
use crate::match_context::BinaryMatchContext;
use crate::repr_view::{ReprOwned, ReprView, ReprViewMut};
use crate::resource::ResourceRef;
use crate::term::{FunClosure, HamtMapStorage, SortedMap, Term};
use crate::{Pid, Port, Ref};
use smallvec::SmallVec;

/// Inline backing store for a `Boxed::Tuple`'s elements (arc A: eliminate the
/// inner-`Vec` heap allocation on the per-message tuple deep-copy -- the top
/// `Vec::from_iter` on the message-passing hot path once the scheduler per-slot
/// drains were fixed). Tuples of arity <= 4 store elements inline in the `Boxed`;
/// larger tuples spill to the heap. `SmallVec<[Term; 4]>` is 40 bytes and fits
/// at the 48-byte `Boxed` floor, so there is no enum-size regression. The hot
/// `deep_copy_boxed` path `.collect()`s into this inline storage; the owned
/// (`ReprOwned::Tuple`) boundary stays `Vec<Term>` and converts at the edge.
pub type TupleElems = SmallVec<[Term; 4]>;

/// Inline graph-destruction frontier. Most term shapes need only a handful of
/// pending children, and cons cells are dismantled one at a time so proper
/// lists retain only the current head and tail here.
type DropWorklist = SmallVec<[Term; 8]>;

/// Inline state for the non-recursive structural copier. Each compound frame
/// schedules one child at a time, so a wide tuple or map does not duplicate its
/// complete frontier on the native stack or in this worklist.
type CopyWorklist = SmallVec<[CopyFrame; 8]>;

/// Completed child terms waiting for their parent compound to be rebuilt.
type CopyResults = SmallVec<[Term; 8]>;

// ---------------------------------------------------------------------------
// Tag constants (define once).
// ---------------------------------------------------------------------------

/// Width of the primary tag in the low bits.
pub(crate) const TAG_BITS: u32 = 3;
/// Mask selecting the primary tag (`word & TAG_MASK`).
pub(crate) const TAG_MASK: u64 = 0b111;
/// Mask selecting the pointer/payload bits (the complement of the tag).
const PTR_MASK: u64 = !TAG_MASK;

/// arc-A per-box refcount-kind flag (bit 48), set on a `TAG_BOXED` word whose
/// payload is refcounted by an ATOMIC `Arc` rather than a non-atomic `Rc`. Set for
/// SHARED-cross-thread boxes (module literals baked into the shared `Arc<DreamModule>`,
/// and off-heap copies -- ETS / persistent_term / cross-scheduler transient); cleared
/// for process-local boxes (the common case, single scheduler thread -> non-atomic Rc,
/// the arc-A win). Bit 48 is 0 for every canonical userspace pointer on 4-level paging
/// (userspace < 2^47), so it never collides with the boxed payload pointer; only
/// `TAG_BOXED` words ever carry it (small ints use bits [63:3] but never reach the
/// boxed refcount path). See `docs/perf/experiments/arc-a-refcount.md`.
const BOXED_ATOMIC_FLAG: u64 = 1 << 48;
/// Pointer bits of a boxed word, excluding both the tag and the atomic flag.
const BOXED_PTR_MASK: u64 = PTR_MASK & !BOXED_ATOMIC_FLAG;

/// Marks a `TAG_CONS` word whose cell is heap-independent and owned by an
/// atomic `Arc`, rather than by a process arena. The primary tag determines
/// whether bit 48 qualifies a box or a cons cell. Arena cells leave it clear
/// and retain their bulk-lifetime discipline.
pub(crate) const CONS_SHARED_FLAG: u64 = BOXED_ATOMIC_FLAG;
/// Pointer bits of a cons word, excluding both the tag and the shared-cell flag.
const CONS_PTR_MASK: u64 = PTR_MASK & !CONS_SHARED_FLAG;

/// Address of the boxed allocation named by `w`, with both DREAM tag bits
/// stripped. Kept here so callers do not duplicate the atomic-box flag mask.
#[inline]
#[cfg(feature = "unsafe-arena")]
pub(crate) fn boxed_addr(w: u64) -> usize {
    (w & BOXED_PTR_MASK) as usize
}

/// Address of the cons cell named by `w`, with the tag and shared-cell flag
/// stripped.
#[inline]
fn cons_addr(w: u64) -> usize {
    (w & CONS_PTR_MASK) as usize
}

thread_local! {
    /// When true, `boxed_alloc` produces ATOMIC (`Arc`, `BOXED_ATOMIC_FLAG`) boxes.
    /// Set by [`with_shared_boxes`] around every construction of a shared-cross-thread
    /// term (module-literal lowering, off-heap copy). Default false = process-local Rc.
    static ALLOC_ATOMIC: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Run `f` with boxed allocations tagged ATOMIC (shared-cross-thread: `Arc`). Nestable
/// and panic-safe (restores the previous mode on scope exit). Wrap the construction of
/// any term that will be SHARED across scheduler threads -- module literals and the
/// off-heap form. A no-op under the `Box`-RAII flip (no refcount). arc A.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub(crate) fn with_shared_boxes<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ALLOC_ATOMIC.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(ALLOC_ATOMIC.with(|c| c.replace(true)));
    f()
}

/// True if `w` is a boxed word whose payload is atomically (`Arc`) refcounted.
///
/// Only the refcounting collector flip (`unsafe-arena`, non-`safe-cons-box`)
/// distinguishes `Arc` from `Rc` boxes; the RAII flip has no refcount to
/// dispatch on, so this and its callers are gated to that build.
#[cfg(feature = "unsafe-arena")]
#[inline]
pub(crate) fn boxed_is_atomic(w: u64) -> bool {
    #[cfg(not(feature = "safe-cons-box"))]
    {
        w & BOXED_ATOMIC_FLAG != 0
    }
    #[cfg(feature = "safe-cons-box")]
    {
        let _ = w;
        false
    }
}

/// True when `w` names an atomically reference-counted off-heap cons cell.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
fn cons_is_shared(w: u64) -> bool {
    w & CONS_SHARED_FLAG != 0
}

/// Set the atomic-box allocation mode, returning the previous value (for RAII
/// restore -- e.g. `OffHeapScope`). arc A.
#[inline]
pub(crate) fn set_alloc_atomic(v: bool) -> bool {
    ALLOC_ATOMIC.with(|c| c.replace(v))
}

/// True if word `w` is safe to `clone`/`drop` from more than one scheduler
/// thread: an immediate, an off-heap cons cell with atomic ownership, or a
/// boxed word whose payload is ATOMICALLY (`Arc`) refcounted (built off-heap or
/// under [`with_shared_boxes`]). Process-local arena cons cells and non-atomic
/// (`Rc`) boxes return `false`. The independently owned safe representations
/// clone their storage instead of sharing it, so this is always `true` there.
#[inline]
pub(crate) fn is_atomically_owned_word(w: u64) -> bool {
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    {
        match w & TAG_MASK {
            TAG_BOXED => boxed_is_atomic(w),
            TAG_CONS => cons_is_shared(w),
            _ => true,
        }
    }
    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    {
        // The safe representations deep-clone independently owned storage.
        let _ = w;
        true
    }
}

/// `0b000` -- a pointer to a heap [`Boxed`] payload.
pub(crate) const TAG_BOXED: u64 = 0b000;
/// `0b001` -- a pointer to a heap [`ConsCell`].
pub(crate) const TAG_CONS: u64 = 0b001;
/// `0b010` -- a small integer; bits `[63:3]` are a sign-extended `i61`.
pub(crate) const TAG_SMALL: u64 = 0b010;
/// `0b011` -- an immediate atom; bits `[63:3]` carry the canonical process-
/// global registry index ([`crate::atom_registry`]). The canonical
/// `erly_symbols::Atom` string is recovered by `resolve`-ing the index in the
/// trait-impl / projection paths (ADR 0013 section 1.3, task #40 step-b flip).
pub(crate) const TAG_ATOM: u64 = 0b011;
/// `0b110` -- a special immediate; bits `[5:3]` select the subtag.
const TAG_SPECIAL: u64 = 0b110;

/// Shift of the special immediate's secondary subtag (bits `[5:3]`).
const SPECIAL_SUBTAG_SHIFT: u32 = 3;
/// `nil` (`[]`) subtag.
const SPECIAL_NIL: u64 = 0;
/// `non_value` (the `THE_NON_VALUE` sentinel) subtag.
const SPECIAL_NON_VALUE: u64 = 1;

/// The `nil` immediate word: `(SPECIAL_NIL << 3) | TAG_SPECIAL` = `0b110` = 6.
pub(crate) const NIL_WORD: u64 = (SPECIAL_NIL << SPECIAL_SUBTAG_SHIFT) | TAG_SPECIAL;
/// The `non_value` immediate word: `(SPECIAL_NON_VALUE << 3) | TAG_SPECIAL`
/// = `0b01_110` = 14.
pub(crate) const NON_VALUE_WORD: u64 = (SPECIAL_NON_VALUE << SPECIAL_SUBTAG_SHIFT) | TAG_SPECIAL;

/// The `i61` small-integer range: `[-2^60, 2^60 - 1]`.
pub(crate) const SMALL_MIN: i64 = -(1i64 << 60);
pub(crate) const SMALL_MAX: i64 = (1i64 << 60) - 1;

// ---------------------------------------------------------------------------
// Heap payloads.
// ---------------------------------------------------------------------------

/// The discriminant carried in a [`Boxed`] header word (OTP's boxed-object
/// header-tag analogue). Every payload type is the IDENTICAL owned value the
/// pre-N3 boxed enum held -- N3 is a storage flip (where the discriminant
/// lives: inline in the word vs. a heap header), not a payload redesign.
#[derive(Debug)]
pub(crate) enum Boxed {
    /// A bignum (always outside `i64` range by the demote invariant).
    BigInt(NumBigInt),
    /// An IEEE 754 double (boxed per ADR 0013; DREAM is integer-bound).
    Float(f64),
    /// An Erlang reference (160-bit id array; OTP boxes refs too).
    Ref(Ref),
    /// A MAGIC reference: a real `Ref` (is_reference-true, ref-ordered, prints
    /// as `#Ref<...>`) that ALSO carries an opaque compiled program (ETS
    /// match-spec, compiled regex, compiled binary pattern). Projects as
    /// [`ReprView::Ref`] -- indistinguishable from an ordinary ref to every
    /// consumer except the BIF that recovers its payload via
    /// `Term::magic_payload`. The `erly_symbols::Ref` identity drives every term
    /// observable; the payload rides along, opaque, and frees with the term.
    /// ADR 0013 section 3 (magic refs).
    ///
    /// BOXED: `(Ref, MagicPayload)` is ~64 bytes and magic refs are RARE (ETS
    /// match-spec / compiled regex / binary pattern only). After `Fun` is boxed
    /// this is the next variant inflating every common boxed alloc; boxing it
    /// drops `Boxed` to the `Ref`-bound floor (48 bytes). `Ref` itself stays
    /// inline -- it is hot (every monitor / spawn / `make_ref`).
    MagicRef(Box<(Ref, crate::MagicPayload)>),
    /// A closure (fun term). BOXED: `FunClosure` is 128 bytes (env `Vec` +
    /// lambda metadata) -- by far the largest payload, and a COLD one (closures
    /// are rare next to tuple/map/binary construction). Inlining it forced every
    /// boxed term -- atom, float, small tuple -- to allocate the full
    /// `size_of::<Boxed>()`. Boxing the giant shrinks `Boxed` from 128 to ~64
    /// bytes, so the common shapes allocate roughly half as much (metered by
    /// `benches/term_alloc.rs`).
    Fun(Box<FunClosure>),
    /// A port identifier -- boxed (canonical identity needs the node table).
    Port(Port),
    /// A resource (opaque, reference-counted NIF handle).
    Resource(ResourceRef),
    /// A process identifier -- boxed (canonical identity needs the node table).
    Pid(Pid),
    /// A tuple of arbitrary arity. Elements inline (<= 4) or heap-spilled via
    /// [`TupleElems`].
    Tuple(TupleElems),
    /// A small (sorted-Vec) map (<= 32 entries).
    Map(SortedMap),
    /// A large (HAMT) map (> 32 entries).
    HamtMap(std::sync::Arc<HamtMapStorage>),
    /// A whole-byte binary window over atomically reference-counted storage.
    /// Cross-process copies, large sub-binaries, and match contexts retain the
    /// bytes without sharing the outer term box.
    Binary(BinaryData),
    /// A sub-byte bitstring.
    BitBinary(BitBinary),
    /// An internal binary match context (transient interpreter value).
    MatchContext(BinaryMatchContext),
    /// A native-record instance (OTP 29 typed records, opcodes 186-191).
    /// BOXED behind a `Box` -- like `Fun`/`MagicRef`, native records are a COLD,
    /// larger payload (`NativeRecord` carries a `Vec` of field pairs) that must
    /// not inflate every common boxed alloc. The interior field VALUES are GC-
    /// traced interior `Term` slots (see `visit_boxed_interior_slots` /
    /// `deep_copy_boxed`).
    NativeRecord(Box<crate::term::NativeRecord>),
}

const _: () = {
    assert!(std::mem::size_of::<Boxed>() == 48);
    assert!(std::mem::align_of::<Boxed>() == 8);
};

/// A list cons cell: head (CAR) and tail (CDR). 16 bytes, 8-aligned.
#[derive(Debug)]
#[repr(C)]
pub(crate) struct ConsCell {
    pub head: Term,
    pub tail: Term,
}

// ---------------------------------------------------------------------------
// The classified tag (safe surface).
// ---------------------------------------------------------------------------

/// The classification of a `Term` word: the primary shape, decided by a single
/// 3-bit mask. Heap shapes carry no payload here -- callers deref via
/// [`boxed_ref`] / [`cons_ref`] when they need it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tag {
    /// A boxed heap payload (`0b000`).
    Boxed,
    /// A cons cell (`0b001`).
    Cons,
    /// A small integer; the decoded value rides along.
    Small(i64),
    /// An immediate atom; the canonical registry index rides along.
    Atom(u32),
    /// The empty list `[]`.
    Nil,
    /// The internal `non_value` sentinel.
    NonValue,
}

/// Classify a word by its primary tag. Pure bit ops; no `unsafe`.
#[inline]
pub(crate) fn classify(w: u64) -> Tag {
    match w & TAG_MASK {
        TAG_SMALL => Tag::Small(small_decode(w)),
        TAG_ATOM => Tag::Atom(atom_decode(w)),
        TAG_BOXED => Tag::Boxed,
        TAG_CONS => Tag::Cons,
        TAG_SPECIAL => {
            if w == NIL_WORD {
                Tag::Nil
            } else if w == NON_VALUE_WORD {
                Tag::NonValue
            } else {
                panic!("Term word has an unclaimed special subtag: {w:#x}")
            }
        }
        other => panic!("Term word has a reserved/unclaimed primary tag {other:#b}: {w:#x}"),
    }
}

/// Classify every current primary tag and boxed payload for the temporary
/// one-way family migration ledger.
///
/// This safe facade lives in the tagged kernel so its `Boxed` match is
/// exhaustive over the physical representation. Adding a boxed variant makes
/// this proof fail to compile until the migration ledger classifies it.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn migration_family(term: &Term) -> crate::legacy_family_bridge::MigrationTermFamily {
    use crate::legacy_family_bridge::MigrationTermFamily;

    let word = term.raw_word();
    match classify(word) {
        Tag::Small(_) | Tag::Atom(_) | Tag::Nil | Tag::NonValue => MigrationTermFamily::Immediate,
        Tag::Cons => MigrationTermFamily::Cons,
        Tag::Boxed => {
            // SAFETY: `word` classified as the live boxed allocation owned by
            // `term`; the returned borrow remains bounded by this function.
            match unsafe { boxed_ref(word) } {
                Boxed::BigInt(_) => MigrationTermFamily::BigInt,
                Boxed::Float(_) => MigrationTermFamily::Float,
                Boxed::Ref(_) => MigrationTermFamily::Ref,
                Boxed::MagicRef(_) => MigrationTermFamily::MagicRef,
                Boxed::Fun(_) => MigrationTermFamily::Fun,
                Boxed::Port(_) => MigrationTermFamily::Port,
                Boxed::Resource(_) => MigrationTermFamily::Resource,
                Boxed::Pid(_) => MigrationTermFamily::Pid,
                Boxed::Tuple(_) => MigrationTermFamily::Tuple,
                Boxed::Map(_) => MigrationTermFamily::FlatMap,
                Boxed::HamtMap(_) => MigrationTermFamily::HamtMap,
                Boxed::Binary(_) => MigrationTermFamily::Binary,
                Boxed::BitBinary(_) => MigrationTermFamily::BitBinary,
                Boxed::MatchContext(_) => MigrationTermFamily::MatchContext,
                Boxed::NativeRecord(_) => MigrationTermFamily::NativeRecord,
            }
        }
    }
}

/// Fast small-integer probe: return the fixnum iff the word is a small int,
/// WITHOUT building a full [`ReprView`].
///
/// The general [`view`] classifies every shape and materialises a `ReprView`;
/// it is not `#[inline]` (it would bloat the ~7800 whole-`view` match sites),
/// so cross-crate callers pay an out-of-line call even when they only want the
/// `Int` arm. The `gc_bif` int-fast path probes both operands for a small int
/// per arithmetic opcode -- the hottest classifier caller on the interpreted
/// rows -- so it routes through this instead: `#[inline]` + a single tag
/// compare, so it folds into the caller and the boxed re-classification never
/// runs. Byte-identical to `matches!(view(t), ReprView::Int(n))` because both
/// decide on the same `TAG_SMALL` word (see [`classify`]).
#[inline]
pub(crate) fn small_int(t: &Term) -> Option<i64> {
    let w = t.raw_word();
    if w & TAG_MASK == TAG_SMALL {
        Some(small_decode(w))
    } else {
        None
    }
}

/// Does this word name a heap payload (boxed or cons) that a cross-boundary copy
/// must deep-copy, vs. an immediate that copies as a bare word?
///
/// The boxed (`0b000`) and cons (`0b001`) tags are the only two heap shapes;
/// every other primary tag is an immediate (small int / nil / non_value).
/// Equivalent to `!is_immed(obj)` in OTP's `copy_object_x`
/// (`erts/emulator/beam/copy.c:54`), the guard that short-circuits the
/// size-then-copy work for immediates. Pure bit op; no `unsafe`, no deref.
#[inline]
pub(crate) fn is_heap_word(w: u64) -> bool {
    matches!(w & TAG_MASK, TAG_BOXED | TAG_CONS)
}

// ---------------------------------------------------------------------------
// Immediate encode/decode (no `unsafe`; pure bit ops, here for locality).
// ---------------------------------------------------------------------------

/// Range-check `n` and encode it as a small-int word, or `None` if it must box.
#[inline]
pub(crate) fn small_encode(n: i64) -> Option<u64> {
    if (SMALL_MIN..=SMALL_MAX).contains(&n) {
        // Shift the value left past the tag; the value's high bits are clear
        // within the i61 range, so the OR cannot clobber them.
        Some(((n as u64) << TAG_BITS) | TAG_SMALL)
    } else {
        None
    }
}

/// Decode a small-int word. ARITHMETIC right shift sign-extends, mirroring
/// OTP `_unchecked_signed_val` (`erl_term.h:280`).
#[inline]
pub(crate) fn small_decode(w: u64) -> i64 {
    (w as i64) >> TAG_BITS
}

/// Encode a canonical atom registry index as an immediate atom word.
///
/// The index is the process-global [`crate::atom_registry`] index (24-bit
/// ceiling, `INDEX_CEILING`), shifted past the 3 tag bits. It rides in bits
/// `[63:3]` with room to spare; the canonical `Atom` string is NOT carried in
/// the word (recovered via `atom_registry::resolve` -- the ADR 0004 lossy-
/// reverse path, now backed by an immortal registry).
#[inline]
pub(crate) fn atom_encode(index: u32) -> u64 {
    ((index as u64) << TAG_BITS) | TAG_ATOM
}

/// Decode an immediate atom word to its canonical registry index. LOGICAL right
/// shift (the index is unsigned); mirrors [`small_decode`]'s shape.
#[inline]
pub(crate) fn atom_decode(w: u64) -> u32 {
    (w >> TAG_BITS) as u32
}

// ---------------------------------------------------------------------------
// Pointer primitives -- the actual `unsafe`, with Strict/Exposed Provenance.
// ---------------------------------------------------------------------------

/// Recover the boxed pointer from a `0b000` word.
///
/// # Safety
/// `w` MUST be a `0b000`-tagged word produced by [`boxed_alloc`] from a live,
/// not-yet-freed allocation whose provenance was exposed. `Term`'s `Drop` is
/// the only freer; the caller guarantees the allocation is alive for the
/// duration of the returned pointer's use.
#[inline]
unsafe fn boxed_ptr(w: u64) -> *mut Boxed {
    // arc A: strip both the tag and the atomic flag (bit 48) to recover the pointer.
    core::ptr::with_exposed_provenance_mut((w & BOXED_PTR_MASK) as usize)
}

/// Recover the cons pointer from a `0b001` word.
///
/// # Safety
/// As [`boxed_ptr`], for a `0b001`-tagged cons word.
#[inline]
unsafe fn cons_ptr(w: u64) -> *mut ConsCell {
    core::ptr::with_exposed_provenance_mut(cons_addr(w))
}

/// Allocate a boxed payload, expose its provenance, and return the tagged word.
///
/// `expose_provenance()` returns the allocation's address *and* records its
/// exposure, so the later `with_exposed_provenance_mut` recovery in
/// [`boxed_ptr`] is sound. The tag is OR-ed into the known-zero low 3 bits of
/// the 8-aligned address -- no pointer-to-int `as` cast, no provenance loss.
///
/// Two lifetime disciplines, selected by the ADR-0009 `unsafe-arena` flip:
///
/// - **Default / `safe-cons-box` (flip OFF):** `Box`-RAII -- one owner, freed by
///   the single `Term::Drop` that consumes it (`boxed_take` -> `Box::from_raw`).
/// - **`unsafe-arena` (flip ON, C4 design section 9.11 option a):** `Arc<Boxed>`
///   -- the payload is reference-counted. Cons cells move, word-copy-share
///   (`clone_word`'s `TAG_CONS` arm is a word copy), and are reclaimed in bulk by
///   the Cheney scan, so a boxed payload reachable from a cons head can be
///   referenced by more than one cell / register with no single well-defined
///   `Box`-RAII owner. Refcounting removes the "freed while still referenced"
///   premise (9.11.1): the payload frees only at strong-count zero. This is OTP's
///   `sweep_off_heap` refc-the-off-heap-objects model (`erl_gc.c:3001-3074`)
///   applied uniformly to DREAM's boxed set. A fresh `boxed_alloc` always starts
///   at strong_count == 1; sharing happens only via `clone_word`'s `TAG_BOXED`
///   arm (an `Arc` increment), NEVER across a process boundary (`deep_copy_word`
///   makes a fresh box -- SE-10).
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
#[allow(clippy::arc_with_non_send_sync)]
pub(crate) fn boxed_alloc(b: Boxed) -> u64 {
    // arc A: a SHARED-cross-thread box (module literal / off-heap, marked by
    // `with_shared_boxes`) is refcounted by an ATOMIC `Arc` and carries
    // `BOXED_ATOMIC_FLAG`; a process-local box uses a NON-ATOMIC `Rc` (the win --
    // no atomic RMW on the single-scheduler-thread clone/drop hot path).
    // `Boxed` is structurally !Send because nested raw `Term`s carry the same
    // process-local marker. The Arc is intentionally erased to a tagged raw
    // word here; only `OffHeapTerm` certifies that the complete nested graph was
    // allocated with atomic backing before it can cross a thread boundary.
    if ALLOC_ATOMIC.with(|c| c.get()) {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_boxed_allocation(
            &b,
            crate::storage_observation::BoxedStorage::SharedArc,
        );
        let addr = std::sync::Arc::into_raw(std::sync::Arc::new(b)).expose_provenance() as u64;
        debug_assert_eq!(
            addr & (TAG_MASK | BOXED_ATOMIC_FLAG),
            0,
            "boxed pointer must be 8-aligned and not use bit 48 (arc-A atomic flag)"
        );
        addr | TAG_BOXED | BOXED_ATOMIC_FLAG
    } else {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_boxed_allocation(
            &b,
            crate::storage_observation::BoxedStorage::LocalRc,
        );
        // Classify the off-heap binary payload BEFORE the move into the `Rc`:
        // the ledger records it at registration so it travels with the record
        // through promotion, and a surviving box's payload is then known
        // without re-walking the term graph at collection time.
        let binary_words = shallow_refc_binary_words(&b);
        let addr = std::rc::Rc::into_raw(std::rc::Rc::new(b)).expose_provenance() as u64;
        debug_assert_eq!(
            addr & (TAG_MASK | BOXED_ATOMIC_FLAG),
            0,
            "boxed pointer must be 8-aligned and not use bit 48 (arc-A atomic flag)"
        );
        let word = addr | TAG_BOXED;
        // The process region owns allocation provenance even though the Rc
        // payload itself is separately allocated. Record only this box's
        // shallow BEAM footprint: nested boxes and cons cells register their
        // own allocations, so recursive sizes would double count them.
        let term = std::mem::ManuallyDrop::new(Term::from_raw_word(word));
        crate::arena::account_young_box_alloc(
            boxed_addr(word),
            term.shallow_heap_word_size() as usize,
            binary_words,
        );
        word
    }
}

/// Off-heap refc binary payload retained by this box itself, in BEAM words.
///
/// The arena's per-box analogue of OTP's `MSO(p).overhead` contribution: each
/// refcounted binary header charges `orig_size / sizeof(Eterm)`, the *whole*
/// retained allocation rather than the visible subrange, because that is what
/// dropping the box would release. A value under OTP's on-heap threshold lives
/// in the heap proper, charges nothing here, and is already covered by the
/// ordinary word budget.
///
/// SHALLOW by the same reasoning as [`Term::shallow_heap_word_size`]: a nested
/// binary is reached through its own box, which registers its own allocation, so
/// a recursive walk would double count. Every non-binary shape contributes 0.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
fn shallow_refc_binary_words(b: &Boxed) -> usize {
    /// Bytes per BEAM word on the supported 64-bit targets: the
    /// `sizeof(Eterm)` divisor OTP applies when charging binary overhead.
    const BEAM_WORD_BYTES: usize = 8;

    let info = match b {
        Boxed::Binary(data) => data.refc_info(),
        Boxed::BitBinary(bits) => bits.refc_info(),
        _ => return 0,
    };
    info.map_or(0, |info| info.size / BEAM_WORD_BYTES)
}

/// `Box`-RAII variant of [`boxed_alloc`] (flip OFF -- the default + `safe-cons-box`).
/// See the `unsafe-arena` variant for the refcounted form.
#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
#[inline]
pub(crate) fn boxed_alloc(b: Boxed) -> u64 {
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_boxed_allocation(
        &b,
        crate::storage_observation::BoxedStorage::Owned,
    );
    let addr = Box::into_raw(Box::new(b)).expose_provenance();
    (addr as u64) | TAG_BOXED
}

/// Build a tuple from its internal element store without converting through a
/// temporary `Vec`.
///
/// Callers that need an atomically owned off-heap box enter
/// [`crate::OffHeapScope`] before calling this helper.
#[inline]
pub(crate) fn tuple_from_elems(elems: TupleElems) -> Term {
    Term::from_raw_word(boxed_alloc(Boxed::Tuple(elems)))
}

/// Allocate a cons cell, expose its provenance, and return the tagged word.
/// See [`boxed_alloc`] for the provenance discipline.
///
/// Two interchangeable allocation strategies, selected by the ADR-0009
/// `safe-cons-box` opt-out (default OFF -> the slab POOL is the canonical cons
/// path; enabling `safe-cons-box` reverts to the safe `Box` path). Both produce
/// a `0b001`-tagged word over an 8-aligned cell with identical RAII semantics;
/// see [`cons_take`] for the matching free.
#[cfg(feature = "safe-cons-box")]
#[inline]
pub(crate) fn cons_alloc(head: Term, tail: Term) -> u64 {
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_cons_allocation(
        crate::storage_observation::TermConsStorage::OwnedBox,
    );
    let addr = Box::into_raw(Box::new(ConsCell { head, tail })).expose_provenance();
    (addr as u64) | TAG_CONS
}

/// Pool-allocating variant of [`cons_alloc`] (the C4 sieve lever, the default).
/// Hands the cell out of the calling thread's slab pool instead of the global
/// allocator.
#[cfg(all(not(feature = "safe-cons-box"), not(feature = "unsafe-arena")))]
#[inline]
pub(crate) fn cons_alloc(head: Term, tail: Term) -> u64 {
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_cons_allocation(
        crate::storage_observation::TermConsStorage::ThreadLocalPool,
    );
    let ptr = crate::cons_pool::alloc_cell(head, tail);
    (ptr.expose_provenance() as u64) | TAG_CONS
}

/// Arena-allocating variant of [`cons_alloc`] (the C4 copying-collector flip,
/// C2 component 2, design section 9.3). When a real per-process young `Region`
/// is installed in the `current_arena` thread-local (the scheduler set it at
/// context-IN), bump the cons cell into THAT region: the cell is owned by the
/// process's young heap and reclaimed in bulk by the Cheney scan, never freed by
/// `Drop`.
///
/// **The reference-counted fallback (SE-6).** When no arena is installed -- the pointer
/// is null (outside any process slot: loader literals, BIF setup, the test
/// harness) or the copy-into sentinel (an S1 `copy_into` scope with no scheduler
/// arena) -- fall back to the heap-independent `Box` form, exactly as
/// `safe-cons-box` does. A literal cons list built outside a slot is GC-
/// independent, mirroring OTP's separate non-moving literal area
/// (`erts_garbage_collect_literals`, `erl_gc.c:1105`). An atomic `Arc` owns the
/// out-of-slot cell because the same path also backs detached messages, ETS
/// values, and other finite-lived off-heap terms. Bit 48 distinguishes these
/// cells from arena-owned cells so ordinary `Term` drop can reclaim them.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) fn cons_alloc(head: Term, tail: Term) -> u64 {
    let arena = crate::arena::current_arena_ptr();
    if arena.is_null() || arena == crate::arena::copy_into_sentinel() {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_cons_allocation(
            crate::storage_observation::TermConsStorage::SharedArc,
        );
        // No process arena in scope: immutable, heap-independent shared storage.
        // `ConsCell` is structurally !Send because its nested `Term`s carry the
        // process-local marker. The raw tagged word erases that type property;
        // `OffHeapTerm` is the boundary that certifies the complete nested graph
        // was detached before it may cross threads.
        #[allow(clippy::arc_with_non_send_sync)]
        let cell = std::sync::Arc::new(ConsCell { head, tail });
        let addr = std::sync::Arc::into_raw(cell).expose_provenance() as u64;
        debug_assert_eq!(
            addr & (TAG_MASK | CONS_SHARED_FLAG),
            0,
            "cons pointer must be 8-aligned and not use bit 48"
        );
        addr | TAG_CONS | CONS_SHARED_FLAG
    } else {
        // In a process slot: bump the running process's young `Region`. The
        // head/tail words are MOVED in (`into_raw_forget`), so the cell owns
        // them and neither double-frees.
        // SAFETY: `arena` is a live, slot-stable `*mut Region` the scheduler
        // installed at context-IN (`ProcessHeap::young_region_ptr` to the
        // young field inside the boxed region pair, move-stable per S3a'); the
        // running scheduler thread holds the only `&mut` to it (`ProcessHeap`
        // is `Send + !Sync`).
        let cp = unsafe {
            crate::arena_kernel::region_bump(arena, head.into_raw_forget(), tail.into_raw_forget())
        };
        // K3 alloc-pressure: count this in-slot cons against the young soft cap
        // and trip the pressure flag at the cap, so a process that allocates a
        // large list within one slot forces an early yield -> slot-boundary GC
        // (the DREAM analogue of C BEAM's `test_heap`/`HAlloc` GC-on-overflow).
        crate::arena::account_young_alloc(2);
        cp.retag_word()
    }
}

/// Borrow a boxed payload from a live word.
///
/// # Safety
/// `w` is a live `0b000` boxed word; the returned reference must not outlive
/// the owning `Term`.
#[inline]
pub(crate) unsafe fn boxed_ref<'a>(w: u64) -> &'a Boxed {
    // SAFETY: by the fn contract `w` is a live boxed word, so `boxed_ptr`
    // yields a valid, properly-aligned, initialized pointer; the borrow is
    // tied to the caller-supplied lifetime which does not outlive the Term.
    unsafe { &*boxed_ptr(w) }
}

/// Borrow the private whole-byte binary storage behind `t`.
///
/// This keeps the tagged-word dereference and backing-window type inside the
/// term crate while letting the safe `Term` facade implement checked binary
/// operations without projecting the value twice.
#[inline]
pub(crate) fn binary_data(t: &Term) -> Option<&BinaryData> {
    let w = t.raw_word();
    if classify(w) != Tag::Boxed {
        return None;
    }
    // SAFETY: `w` classified as a live boxed word owned by `t`; the returned
    // borrow is tied to `t` and the match rejects every other boxed shape.
    match unsafe { boxed_ref(w) } {
        Boxed::Binary(binary) => Some(binary),
        _ => None,
    }
}

/// Mutably borrow a boxed payload from a live word.
///
/// # Safety
/// `w` is a live `0b000` boxed word uniquely owned by the caller's `&mut
/// Term`; the returned reference must not outlive that borrow and no other
/// reference to the payload may exist.
#[inline]
pub(crate) unsafe fn boxed_mut<'a>(w: u64) -> &'a mut Boxed {
    // SAFETY: by the fn contract `w` is a live boxed word uniquely owned via
    // the caller's `&mut Term`, so `boxed_ptr` yields a valid unique pointer.
    unsafe { &mut *boxed_ptr(w) }
}

/// Project a uniquely owned match-context payload without changing its box.
///
/// The arena representation permits word-copy sharing, so an `&mut Term` is
/// not by itself proof that the referenced allocation is unique. Rebuilding
/// the erased owner and asking `Rc` or `Arc` for a mutable reference proves
/// that there are no sibling strong owners and no weak owners before exposing
/// the payload.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) fn match_context_mut_unique(term: &mut Term) -> Option<&mut BinaryMatchContext> {
    let word = term.raw_word();
    if classify(word) != Tag::Boxed {
        return None;
    }

    let context = if boxed_is_atomic(word) {
        // SAFETY: classification above proves that `word` is the live boxed
        // allocation owned by `term`. The atomic flag identifies the `Arc`
        // allocation path, and `boxed_ptr` recovers the exact pointer passed
        // through `Arc::into_raw`. `ManuallyDrop` keeps this reconstructed
        // handle from consuming the strong owner still represented by `term`.
        let mut owner = std::mem::ManuallyDrop::new(unsafe {
            std::sync::Arc::from_raw(boxed_ptr(word) as *const Boxed)
        });
        let boxed = std::sync::Arc::get_mut(&mut owner)?;
        match boxed {
            Boxed::MatchContext(context) => std::ptr::from_mut(context),
            _ => return None,
        }
    } else {
        // SAFETY: classification above proves that `word` is the live boxed
        // allocation owned by `term`. Absence of the atomic flag identifies
        // the `Rc` allocation path, and `boxed_ptr` recovers the exact pointer
        // passed through `Rc::into_raw`. `ManuallyDrop` preserves the strong
        // owner encoded in `term` when this temporary handle leaves scope.
        let mut owner = std::mem::ManuallyDrop::new(unsafe {
            std::rc::Rc::from_raw(boxed_ptr(word) as *const Boxed)
        });
        let boxed = std::rc::Rc::get_mut(&mut owner)?;
        match boxed {
            Boxed::MatchContext(context) => std::ptr::from_mut(context),
            _ => return None,
        }
    };

    // SAFETY: `Rc::get_mut` and `Arc::get_mut` succeed only when this strong
    // owner is unique and no weak owners exist. The exact variant match proves
    // that `context` addresses a `BinaryMatchContext` within that allocation.
    // Neither branch moves the allocation or changes `term`, so it remains
    // live for the returned borrow. The caller's exclusive `&mut Term` borrow
    // prevents replacing or dropping the owner for that lifetime.
    Some(unsafe { &mut *context })
}

/// Box-owned projection of a match-context payload.
///
/// In this representation every boxed term has one independent `Box` owner,
/// and cloning a term deep-copies the allocation. The caller's `&mut Term`
/// therefore supplies the uniqueness proof directly.
#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
#[inline]
pub(crate) fn match_context_mut_unique(term: &mut Term) -> Option<&mut BinaryMatchContext> {
    let word = term.raw_word();
    if classify(word) != Tag::Boxed {
        return None;
    }

    // SAFETY: classification proves a live boxed word, the Box representation
    // has exactly one owner, and `term` is exclusively borrowed. Matching the
    // exact variant ties the returned payload borrow to that owner.
    match unsafe { boxed_mut(word) } {
        Boxed::MatchContext(context) => Some(context),
        _ => None,
    }
}

/// Borrow a cons cell from a live word.
///
/// # Safety
/// `w` is a live `0b001` cons word; the returned reference must not outlive
/// the owning `Term`.
#[inline]
pub(crate) unsafe fn cons_ref<'a>(w: u64) -> &'a ConsCell {
    // SAFETY: by the fn contract `w` is a live cons word, so `cons_ptr` yields
    // a valid, properly-aligned, initialized pointer.
    unsafe { &*cons_ptr(w) }
}

/// Mutably borrow a cons cell from a live word.
///
/// # Safety
/// As [`cons_ref`], plus the caller holds unique `&mut Term` ownership.
#[inline]
pub(crate) unsafe fn cons_mut<'a>(w: u64) -> &'a mut ConsCell {
    // SAFETY: by the fn contract `w` is a live cons word uniquely owned via
    // the caller's `&mut Term`.
    unsafe { &mut *cons_ptr(w) }
}

/// Consume one reference to a boxed payload and yield the owned [`Boxed`] value,
/// releasing this reference's claim on the allocation.
///
/// # Safety
/// `w` is a live `0b000` boxed word; THIS reference is consumed EXACTLY ONCE and
/// `w` is never used by this owner again.
///
/// Two disciplines (the ADR-0009 `unsafe-arena` flip):
///
/// - **Default / `safe-cons-box`:** the word is the sole `Box`-RAII owner;
///   `Box::from_raw` reclaims the exact allocation `boxed_alloc` produced and
///   moves the payload out.
/// - **`unsafe-arena` (C4 9.11):** the word is one `Arc<Boxed>` reference.
///   `Arc::from_raw` reclaims THIS reference. If it was the last
///   (`Arc::try_unwrap` succeeds) the payload moves out and the allocation frees.
///   If shared (refcount was > 1), the returned `Arc` keeps the payload live while
///   `clone_boxed` copies it, then decrements for the siblings. Either way the
///   allocation frees only at strong-count zero (9.11.1), so a word-copy-shared
///   sibling cell / register / surviving cons head cannot dangle.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) unsafe fn boxed_take(w: u64) -> Boxed {
    // SAFETY: by the fn contract `w` is a live boxed word and THIS reference is
    // consumed once; `from_raw` reclaims exactly the reference `boxed_alloc` /
    // `clone_word` handed out. arc A: dispatch on the atomic flag -- an off-heap /
    // literal box is `Arc`, a process-local box is `Rc`; both share the
    // sole-owner-move / shared-deep-clone shape.
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_drop_action(if boxed_is_atomic(w) {
        crate::storage_observation::TermDropAction::SharedBoxArcRelease
    } else {
        crate::storage_observation::TermDropAction::LocalBoxRcRelease
    });
    if boxed_is_atomic(w) {
        let arc = unsafe { std::sync::Arc::from_raw(boxed_ptr(w) as *const Boxed) };
        match std::sync::Arc::try_unwrap(arc) {
            Ok(payload) => payload,
            Err(arc) => clone_boxed(&arc),
        }
    } else {
        let rc = unsafe { std::rc::Rc::from_raw(boxed_ptr(w) as *const Boxed) };
        match std::rc::Rc::try_unwrap(rc) {
            Ok(payload) => payload,
            Err(rc) => clone_boxed(&rc),
        }
    }
}

/// `Box`-RAII variant of [`boxed_take`] (flip OFF). The word is the sole owner.
///
/// # Safety
/// As the `unsafe-arena` variant; the word is the sole `Box`-RAII owner.
#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
#[inline]
pub(crate) unsafe fn boxed_take(w: u64) -> Boxed {
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_drop_action(
        crate::storage_observation::TermDropAction::OwnedBoxRelease,
    );
    // SAFETY: by the fn contract `w` is a live boxed word consumed once;
    // `Box::from_raw` reclaims the exact allocation `boxed_alloc` produced.
    unsafe { *Box::from_raw(boxed_ptr(w)) }
}

/// Release ONE reference to a boxed payload (the `Drop` boxed arm). Flip OFF:
/// the word is the sole `Box`-RAII owner -- free it and run the payload's `Drop`.
/// Flip ON (C4 9.11): decrement the `Arc`; the payload (and its inner
/// `Resource`/`BitBinary` `Arc`, SE-12) frees only at strong-count zero, so a
/// word-copy-shared sibling cell / register / surviving cons head stays valid.
///
/// # Safety
/// `w` is a live `0b000` boxed word; THIS reference is released EXACTLY ONCE and
/// not used by this owner again.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
unsafe fn boxed_drop(w: u64) {
    // SAFETY: by the fn contract `w` is a live boxed word; `from_raw` reclaims
    // exactly the strong reference this word represents; dropping it decrements and,
    // at zero, frees the `Boxed` (running its own `Drop`, SE-12). arc A: an atomic
    // (`Arc`, off-heap/literal) box vs a non-atomic (`Rc`, process-local) box.
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_drop_action(if boxed_is_atomic(w) {
        crate::storage_observation::TermDropAction::SharedBoxArcRelease
    } else {
        crate::storage_observation::TermDropAction::LocalBoxRcRelease
    });
    if boxed_is_atomic(w) {
        let arc = unsafe { std::sync::Arc::from_raw(boxed_ptr(w) as *const Boxed) };
        drop(arc);
    } else {
        let rc = unsafe { std::rc::Rc::from_raw(boxed_ptr(w) as *const Boxed) };
        drop(rc);
    }
}

/// `Box`-RAII variant of [`boxed_drop`] (flip OFF). The word is the sole owner.
///
/// # Safety
/// As the `unsafe-arena` variant; the word is the sole `Box`-RAII owner.
#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
#[inline]
unsafe fn boxed_drop(w: u64) {
    // SAFETY: by the fn contract `w` is a live, solely-owned boxed word;
    // `boxed_take` -> `Box::from_raw` frees it exactly once. The taken payload's
    // own `Drop` then runs (inner `Arc` decrements for `Resource`/`BitBinary`).
    let payload = unsafe { boxed_take(w) };
    drop(payload);
}

/// Produce another owned reference to the boxed payload `w` names (the `Clone`
/// boxed arm). Flip OFF: a fresh, INDEPENDENT deep-copied `Box` (the pre-N3
/// per-variant `Clone`). Flip ON (C4 9.11): the SAME `Arc` word with its strong
/// count incremented -- two `Term`s sharing one intra-process boxed payload, the
/// new normal under word-copy cons `Clone`. NEVER crosses a process boundary
/// (that path is `deep_copy_word`, which always makes a fresh box -- SE-10).
///
/// # Safety
/// `w` is a live `0b000` boxed word; the returned word is a new owned reference
/// the caller must eventually release via `boxed_drop` / `Term::Drop`.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
unsafe fn boxed_clone_word(w: u64) -> u64 {
    // SAFETY: by the fn contract `w` is a live boxed word. `increment_strong_count`
    // bumps the count for the same allocation without materialising an owned handle;
    // the returned word is byte-identical to `w` (same payload, same atomic flag).
    // arc A: an atomic (`Arc`) box bumps atomically -- required because it is SHARED
    // cross-thread (literal / off-heap); a process-local (`Rc`) box bumps
    // non-atomically -- sound because it is only ever cloned on its owning scheduler
    // thread.
    unsafe {
        if boxed_is_atomic(w) {
            std::sync::Arc::increment_strong_count(boxed_ptr(w) as *const Boxed);
        } else {
            std::rc::Rc::increment_strong_count(boxed_ptr(w) as *const Boxed);
        }
    }
    w
}

/// How many `Term` references share the boxed payload `w` names -- the number of
/// outer holders of this heap cell.
///
/// - **Flip OFF (`Box`-RAII):** always `1`. A `Box`-owned payload has exactly one
///   `Term` owner; a `Clone` deep-copies, so two `Term`s never share one box.
/// - **Flip ON (`Arc<Boxed>`, C4 9.11):** the outer `Arc` strong count. Under
///   word-copy cons `Clone` (SE-5) and `clone_word`'s `TAG_BOXED` arm, N `Term`s
///   can share ONE `Arc<Boxed>` cell (intra-process). This is the count the
///   resource-close hook gates on (`hook.rs`): a `Resource`'s destructor must
///   fire only when the LAST `Term` reference to its box drops, NOT per dead
///   cell -- otherwise a shared box reclaimed via one sibling closes the resource
///   out from under the surviving sibling (SE-12 / the hook's last-reference
///   contract). For a non-boxed word the count is `1` (an immediate / cons is not
///   a refcounted boxed payload).
///
/// SAFE facade (the unsafe deref is discharged internally, same posture as
/// [`clone_word`] / [`drop_word`]): `w` is a valid `Term` word the caller owns.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) fn boxed_strong_count(w: u64) -> usize {
    if w & TAG_MASK != TAG_BOXED {
        return 1;
    }
    // SAFETY: `w` is a live boxed word the caller owns. Reconstruct the handle to
    // read its strong count WITHOUT consuming this reference (`forget` releases the
    // reconstructed handle so the count is unchanged on return). arc A: atomic
    // (`Arc`) vs non-atomic (`Rc`) box.
    if boxed_is_atomic(w) {
        let arc = unsafe { std::sync::Arc::from_raw(boxed_ptr(w) as *const Boxed) };
        let count = std::sync::Arc::strong_count(&arc);
        std::mem::forget(arc);
        count
    } else {
        let rc = unsafe { std::rc::Rc::from_raw(boxed_ptr(w) as *const Boxed) };
        let count = std::rc::Rc::strong_count(&rc);
        std::mem::forget(rc);
        count
    }
}

/// `Box`-RAII variant of [`boxed_strong_count`] (flip OFF): always `1` (a
/// `Box`-owned payload has exactly one `Term` owner). SAFE: no deref.
#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
#[inline]
pub(crate) fn boxed_strong_count(_w: u64) -> usize {
    1
}

/// Take ownership of a cons cell, freeing the allocation, yielding (head, tail).
///
/// # Safety
/// `w` is a live `0b001` cons word, consumed EXACTLY ONCE, never used after.
#[cfg(feature = "safe-cons-box")]
#[inline]
pub(crate) unsafe fn cons_take(w: u64) -> (Term, Term) {
    #[cfg(feature = "test-observability")]
    crate::storage_observation::record_drop_action(
        crate::storage_observation::TermDropAction::OwnedConsBoxRelease,
    );
    // SAFETY: by the fn contract `w` is a live cons word consumed once;
    // `Box::from_raw` reclaims the exact allocation `cons_alloc` produced.
    let cell = unsafe { *Box::from_raw(cons_ptr(w)) };
    (cell.head, cell.tail)
}

/// Pool-freeing variant of [`cons_take`] (the C4 sieve lever, the default).
/// Moves the head/tail `Term`s out of the cell (so they drop in the caller,
/// exactly as the `Box` path does) and returns the 16-byte slot to its owning
/// thread pool's free-list.
///
/// # Safety
/// `w` is a live `0b001` cons word from the pool path, consumed EXACTLY ONCE,
/// never used after.
#[cfg(all(not(feature = "safe-cons-box"), not(feature = "unsafe-arena")))]
#[inline]
pub(crate) unsafe fn cons_take(w: u64) -> (Term, Term) {
    // SAFETY: by the fn contract `w` is a live pool cons word consumed once.
    // `cons_ptr` recovers the slot pointer; `read` moves head/tail out (the
    // caller drops them, same as the Box path); `free_cell` recycles the
    // now-inert slot exactly once.
    unsafe {
        let ptr = cons_ptr(w);
        let cell = ptr.read();
        #[cfg(feature = "test-observability")]
        let route = crate::cons_pool::free_cell(ptr);
        #[cfg(not(feature = "test-observability"))]
        crate::cons_pool::free_cell(ptr);
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_drop_action(match route {
            crate::cons_pool::ConsPoolFreeRoute::Local => {
                crate::storage_observation::TermDropAction::PoolConsLocalRecycle
            }
            crate::cons_pool::ConsPoolFreeRoute::RemoteEnqueue => {
                crate::storage_observation::TermDropAction::PoolConsRemoteEnqueue
            }
            crate::cons_pool::ConsPoolFreeRoute::OrphanAtomicRelease => {
                crate::storage_observation::TermDropAction::PoolConsOrphanAtomicRelease
            }
            crate::cons_pool::ConsPoolFreeRoute::OrphanFinalReclaim => {
                crate::storage_observation::TermDropAction::PoolConsOrphanFinalReclaim
            }
            crate::cons_pool::ConsPoolFreeRoute::UnregisteredLeak => {
                crate::storage_observation::TermDropAction::PoolConsUnregisteredLeak
            }
        });
        (cell.head, cell.tail)
    }
}

/// Arena-era variant of [`cons_take`] (the C4 copying-collector flip, C2).
/// Arena cells do not uniquely own their head/tail, so the projection clones
/// those fields and leaves bulk reclamation to the region. A flagged off-heap
/// cell is reference-counted: if this is its last owner, move the fields out;
/// otherwise clone them and release only this reference.
///
/// # Safety
/// `w` is a live `0b001` cons word consumed exactly once.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
pub(crate) unsafe fn cons_take(w: u64) -> (Term, Term) {
    if cons_is_shared(w) {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_drop_action(
            crate::storage_observation::TermDropAction::SharedConsArcRelease,
        );
        // SAFETY: the shared flag proves `cons_alloc` produced this exact raw
        // `Arc` pointer, and the consumed word owns one strong reference.
        let cell = unsafe { std::sync::Arc::from_raw(cons_ptr(w) as *const ConsCell) };
        match std::sync::Arc::try_unwrap(cell) {
            Ok(cell) => (cell.head, cell.tail),
            Err(cell) => (cell.head.clone(), cell.tail.clone()),
        }
    } else {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_drop_action(
            crate::storage_observation::TermDropAction::RegionConsNoop,
        );
        // SAFETY: an unflagged word names an arena-owned cell. Borrow it for the
        // two share-safe clones; the region retains the original fields.
        unsafe {
            let cell = cons_ref(w);
            (cell.head.clone(), cell.tail.clone())
        }
    }
}

// ---------------------------------------------------------------------------
// Drop / Clone bodies (the safe facade `term.rs` calls).
// ---------------------------------------------------------------------------

thread_local! {
    /// The active graph-destruction worklist on this thread, or null outside a
    /// root `Term::drop`. The pointed-to worklist is owned by that root's stack
    /// frame. A raw pointer makes this TLS destructor-free: a term held by some
    /// other thread-local may safely begin dropping during TLS teardown without
    /// depending on the destruction order of two TLS values.
    static DROP_WORKLIST: std::cell::Cell<*mut DropWorklist> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };

    #[cfg(test)]
    static DROP_FRONTIER_MAX: std::cell::Cell<Option<usize>> = const {
        std::cell::Cell::new(None)
    };
}

/// Restores the preceding thread-local worklist pointer before the root-owned
/// worklist drops, including while unwinding from an inner resource destructor.
struct DropWorkGuard {
    installed: *mut DropWorklist,
    previous: *mut DropWorklist,
}

impl DropWorkGuard {
    fn install(worklist: &mut DropWorklist) -> Self {
        let installed = std::ptr::from_mut(worklist);
        let previous = DROP_WORKLIST.with(|slot| slot.replace(installed));
        Self {
            installed,
            previous,
        }
    }
}

#[inline]
fn push_drop_term(worklist: &mut DropWorklist, term: Term) {
    worklist.push(term);
    #[cfg(test)]
    DROP_FRONTIER_MAX.with(|peak| {
        if let Some(previous) = peak.get() {
            peak.set(Some(previous.max(worklist.len())));
        }
    });
}

#[inline]
fn queue_drop_child(worklist: &mut DropWorklist, term: Term) {
    if is_heap_word(term.raw_word()) {
        push_drop_term(worklist, term);
    } else {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_drop_action(
            crate::storage_observation::TermDropAction::ImmediateNoop,
        );
        // The child was moved out of its parent, but immediates own no payload
        // and need no worklist entry or `Drop` call.
        let _ = term.into_raw_forget();
    }
}

impl Drop for DropWorkGuard {
    fn drop(&mut self) {
        DROP_WORKLIST.with(|slot| {
            debug_assert_eq!(slot.get(), self.installed);
            slot.set(self.previous);
        });
    }
}

/// The `Drop` body for a `Term` word. Immediates no-op. The first heap term on
/// a thread establishes an iterative destruction worklist; re-entrant child
/// drops transfer their ownership into that list and return. This bounds Rust
/// stack use for arbitrary nesting through boxed payloads as well as cons heads.
pub(crate) fn drop_word(w: u64) {
    let tag = w & TAG_MASK;
    if tag != TAG_BOXED && tag != TAG_CONS {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_drop_action(
            crate::storage_observation::TermDropAction::ImmediateNoop,
        );
        return;
    }

    // An unflagged arena cons is owned and reclaimed by its Region. It has no
    // per-Term release work, so keep this shipped hot path clear of TLS and a
    // root worklist setup.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    if tag == TAG_CONS && !cons_is_shared(w) {
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_drop_action(
            crate::storage_observation::TermDropAction::RegionConsNoop,
        );
        return;
    }

    let deferred = DROP_WORKLIST.with(|slot| {
        let worklist = slot.get();
        if worklist.is_null() {
            false
        } else {
            // SAFETY: the non-null pointer was installed by the active root's
            // `DropWorkGuard` and names its live, exclusively thread-owned
            // worklist. The root never borrows it across `drop_one_word`, which
            // is the only operation that can re-enter here.
            push_drop_term(unsafe { &mut *worklist }, Term::from_raw_word(w));
            true
        }
    });
    if deferred {
        return;
    }

    let mut pending = DropWorklist::new();
    let _guard = DropWorkGuard::install(&mut pending);
    let mut current = w;
    loop {
        if let DropStep::Cons { head, tail } = drop_one_word(current) {
            // LIFO: retain the tail, then destroy the head before advancing the
            // spine. This keeps a proper list's frontier bounded even when every
            // head is boxed or is itself an iolist.
            queue_drop_child(&mut pending, tail);
            queue_drop_child(&mut pending, head);
        }
        let Some(term) = pending.pop() else {
            break;
        };
        current = term.into_raw_forget();
    }
}

enum DropStep {
    Done,
    Cons { head: Term, tail: Term },
}

/// Destroy one pending word. Immediates no-op; child `Term` fields reached by
/// generated drop glue re-enter [`drop_word`] and are therefore appended to the
/// active worklist.
fn drop_one_word(w: u64) -> DropStep {
    match w & TAG_MASK {
        TAG_BOXED => {
            // SAFETY: a `0b000` word here is a live boxed allocation; THIS owning
            // `Term`'s `Drop` releases exactly one reference. `boxed_drop` frees
            // the payload (flip OFF: the sole `Box`; flip ON: at strong-count
            // zero, decrementing the `Arc` otherwise -- 9.11).
            unsafe { boxed_drop(w) };
            DropStep::Done
        }
        // C4 copying-collector flip (C2 component 2, design section 9.3.2): an
        // unflagged process-arena cons still needs no per-Term release here; its
        // Region owns the cell and reclaims it in bulk. A flagged off-heap cons instead
        // owns one atomic reference and must release it. Dismantle at most one
        // cell so the root worklist controls head-first traversal and frontier
        // size.
        #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
        TAG_CONS => {
            if !cons_is_shared(w) {
                #[cfg(feature = "test-observability")]
                crate::storage_observation::record_drop_action(
                    crate::storage_observation::TermDropAction::RegionConsNoop,
                );
                return DropStep::Done;
            }
            #[cfg(feature = "test-observability")]
            crate::storage_observation::record_drop_action(
                crate::storage_observation::TermDropAction::SharedConsArcRelease,
            );
            // SAFETY: the shared flag proves this word came from the Arc
            // fallback, and this `Term` owns one strong reference.
            let cell = unsafe { std::sync::Arc::from_raw(cons_ptr(w) as *const ConsCell) };
            match std::sync::Arc::try_unwrap(cell) {
                Ok(cell) => DropStep::Cons {
                    head: cell.head,
                    tail: cell.tail,
                },
                Err(cell) => {
                    // Another root owns the complete suffix. Release exactly
                    // this reference and leave its interior intact.
                    drop(cell);
                    DropStep::Done
                }
            }
        }
        #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
        TAG_CONS => {
            // SAFETY: `w` is one live cons word consumed exactly once;
            // `cons_take` frees this cell exactly once and transfers both child
            // ownerships to the root worklist.
            let (head, tail) = unsafe { cons_take(w) };
            DropStep::Cons { head, tail }
        }
        _ => DropStep::Done,
    }
}

/// The `Clone` body for a `Term` word. Immediates return the word verbatim (the
/// fib lever: a register move, no allocation, no drop glue). The arena runtime
/// acquires another shallow owner because process-local lifetime is governed by
/// its collector; the independently-owned representations rebuild the complete
/// structure through [`copy_tree_word`].
pub(crate) fn clone_word(w: u64) -> u64 {
    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    {
        if !is_heap_word(w) {
            #[cfg(feature = "test-observability")]
            crate::storage_observation::record_clone_action(
                crate::storage_observation::TermCloneAction::ImmediateWordCopy,
            );
            return w;
        }
        #[cfg(feature = "test-observability")]
        crate::storage_observation::record_structural_clone_root();
        copy_tree_word(w)
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    match w & TAG_MASK {
        // SAFETY: `w` is a live boxed word; `boxed_clone_word` produces another
        // owned reference to the SAME payload word with its Rc/Arc strong count
        // bumped (intra-process sharing, SE-10/9.11.2 #1).
        TAG_BOXED => {
            #[cfg(feature = "test-observability")]
            crate::storage_observation::record_clone_action(if boxed_is_atomic(w) {
                crate::storage_observation::TermCloneAction::SharedBoxArcRetain
            } else {
                crate::storage_observation::TermCloneAction::LocalBoxRcRetain
            });
            unsafe { boxed_clone_word(w) }
        }
        // C4 copying-collector flip (C2 component 2, design section 9.3.3): an
        // arena cons is a verbatim word copy because the GC decides its
        // lifetime. A flagged off-heap cons is also a word copy after acquiring
        // one atomic strong reference. A copy that must be independent still
        // goes through `Term::copy_into`.
        TAG_CONS => {
            if cons_is_shared(w) {
                #[cfg(feature = "test-observability")]
                crate::storage_observation::record_clone_action(
                    crate::storage_observation::TermCloneAction::SharedConsArcRetain,
                );
                // SAFETY: the shared flag proves `cons_alloc` produced this
                // live Arc pointer. The returned word owns the new reference.
                unsafe {
                    std::sync::Arc::increment_strong_count(cons_ptr(w) as *const ConsCell);
                }
            } else {
                #[cfg(feature = "test-observability")]
                crate::storage_observation::record_clone_action(
                    crate::storage_observation::TermCloneAction::RegionConsWordCopy,
                );
            }
            w
        }
        _ => {
            #[cfg(feature = "test-observability")]
            crate::storage_observation::record_clone_action(
                crate::storage_observation::TermCloneAction::ImmediateWordCopy,
            );
            w
        } // immediate: a true word copy
    }
}

#[derive(Clone, Copy)]
enum CopyKind {
    Cons,
    Tuple,
    Map,
    Fun,
    NativeRecord,
}

enum CopyFrame {
    Visit(u64),
    Resume {
        source: u64,
        kind: CopyKind,
        next_child: usize,
        first_result: usize,
    },
}

/// Number of nodes copied before the sharing memo starts recording.
///
/// A term graph reachable by more than one path must be copied ONCE, not once
/// per path -- otherwise a compact DAG is unfolded into a tree and the copy
/// costs the tree's size. `maps:put/3` on a large map detaches its value into
/// off-heap storage on every insert, so a shared value was re-expanded per
/// put: 200 puts of a 20-deep DAG (20 cells, a million as a tree) exhausted
/// memory, where C BEAM stores a pointer and copies nothing. Reached in the
/// wild through the `inline` compile option, whose `cerl_inline` pass keeps
/// heavily-shared Core Erlang subtrees as map values.
///
/// The memo is not free -- it is a hash insert per compound node -- and the
/// overwhelmingly common copy is a handful of cells on the message-send path,
/// where it would be pure overhead and no graph is large enough to matter. So
/// it stays off until a copy has already visited this many nodes, which keeps
/// small copies exactly as they were and still collapses a large graph: the
/// threshold is crossed within the first few levels, and every repeated
/// subtree after that is a hit.
///
/// Sharing found before the threshold is simply copied twice. That is a
/// bounded amount of duplicate work, not a correctness question.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
const COPY_SHARING_MEMO_THRESHOLD: usize = 64;

/// Structurally copy one term without using the native call stack.
///
/// The copy is independent of the SOURCE -- no word in the result points into
/// the source graph. In the arena representation, sharing INSIDE the source is
/// carried over rather than unfolded once the copy crosses the memo threshold.
/// Sharing is not representable in the independently-owned configurations: a
/// `Term` there owns its whole subtree, and `clone_word` is itself a structural
/// copy. Those configurations compile out the memo and its visit accounting
/// entirely. Immutable HAMT nodes and the Arc-backed interiors of leaf payloads
/// keep their existing sharing as they always did.
///
/// This is where DREAM parts company with OTP's `copy_struct`, which rebuilds
/// every occurrence and so pays a shared graph's TREE size. That difference is
/// deliberate and recorded in `docs/reference/otp-parity-gaps.md` under
/// intentional deviations: the terms are structurally identical and DREAM's is
/// strictly smaller, and without it `maps:put/3` into a large map re-expanded
/// a shared value on every insert.
fn copy_tree_word(root: u64) -> u64 {
    match root & TAG_MASK {
        TAG_BOXED => {
            // SAFETY: `root` is borrowed from a live term for this copy.
            let payload = unsafe { boxed_ref(root) };
            if !matches!(
                payload,
                Boxed::Tuple(_) | Boxed::Map(_) | Boxed::Fun(_) | Boxed::NativeRecord(_)
            ) {
                #[cfg(feature = "test-observability")]
                crate::storage_observation::record_copied_word(Tag::Boxed, Some(payload));
                return boxed_alloc(clone_leaf(payload));
            }
        }
        TAG_CONS => {}
        _ => return root,
    }

    let mut work = CopyWorklist::new();
    let mut results = CopyResults::new();
    // Source word -> the copy already produced for it. Keyed by the source
    // word because that IS the source node's identity: two paths reaching the
    // same node carry the same word.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    let mut memo: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    let mut visited: usize = 0;
    work.push(CopyFrame::Visit(root));

    while let Some(frame) = work.pop() {
        match frame {
            CopyFrame::Visit(source) => {
                // A node already copied on another path is re-used rather than
                // re-copied. `clone_word` is what makes that sound: a boxed
                // word bumps its Rc/Arc strong count and an arena cons is a
                // verbatim word copy the region owns, which is exactly what
                // ordinary sharing-producing Erlang (`X = f(), {X, X}`) does
                // already, so the collector sees nothing new.
                #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
                {
                    if visited >= COPY_SHARING_MEMO_THRESHOLD
                        && matches!(source & TAG_MASK, TAG_CONS | TAG_BOXED)
                        && let Some(&done) = memo.get(&source)
                    {
                        results.push(Term::from_raw_word(clone_word(done)));
                        continue;
                    }
                    visited += 1;
                }
                match source & TAG_MASK {
                    TAG_CONS => {
                        #[cfg(feature = "test-observability")]
                        crate::storage_observation::record_copied_word(Tag::Cons, None);
                        schedule_compound(source, CopyKind::Cons, 2, &mut work, &mut results);
                    }
                    TAG_BOXED => {
                        // SAFETY: every scheduled source word remains owned by the
                        // borrowed root graph for the duration of this copy.
                        let payload = unsafe { boxed_ref(source) };
                        #[cfg(feature = "test-observability")]
                        crate::storage_observation::record_copied_word(Tag::Boxed, Some(payload));
                        match payload {
                            Boxed::Tuple(elems) => schedule_compound(
                                source,
                                CopyKind::Tuple,
                                elems.len(),
                                &mut work,
                                &mut results,
                            ),
                            Boxed::Map(map) => schedule_compound(
                                source,
                                CopyKind::Map,
                                map.len() * 2,
                                &mut work,
                                &mut results,
                            ),
                            Boxed::Fun(fun) => schedule_compound(
                                source,
                                CopyKind::Fun,
                                fun.env.len(),
                                &mut work,
                                &mut results,
                            ),
                            Boxed::NativeRecord(record) => schedule_compound(
                                source,
                                CopyKind::NativeRecord,
                                record.fields.len(),
                                &mut work,
                                &mut results,
                            ),
                            leaf => {
                                results.push(Term::from_raw_word(boxed_alloc(clone_leaf(leaf))))
                            }
                        }
                    }
                    _ => {
                        #[cfg(feature = "test-observability")]
                        crate::storage_observation::record_copied_word(classify(source), None);
                        results.push(Term::from_raw_word(source));
                    }
                }
                // A leaf copy lands in `results` here too; record it so a
                // repeated big binary or bignum is one allocation, not many.
                #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
                if visited >= COPY_SHARING_MEMO_THRESHOLD
                    && matches!(source & TAG_MASK, TAG_BOXED)
                    && !matches!(
                        // SAFETY: `source` is a live boxed word for this copy.
                        unsafe { boxed_ref(source) },
                        Boxed::Tuple(_) | Boxed::Map(_) | Boxed::Fun(_) | Boxed::NativeRecord(_)
                    )
                    && let Some(copied) = results.last()
                {
                    memo.insert(source, copied.raw_word());
                }
            }
            CopyFrame::Resume {
                source,
                kind,
                next_child,
                first_result,
            } => {
                let child_count = copy_child_count(source, kind);
                if next_child < child_count {
                    let child = copy_child_word(source, kind, next_child);
                    work.push(CopyFrame::Resume {
                        source,
                        kind,
                        next_child: next_child + 1,
                        first_result,
                    });
                    work.push(CopyFrame::Visit(child));
                } else {
                    finish_compound(source, kind, first_result, &mut results);
                    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
                    if visited >= COPY_SHARING_MEMO_THRESHOLD
                        && let Some(copied) = results.last()
                    {
                        memo.insert(source, copied.raw_word());
                    }
                }
            }
        }
    }

    assert_eq!(results.len(), 1, "copy worklist produced multiple roots");
    results
        .pop()
        .expect("copy worklist must produce exactly one root")
        .into_raw_forget()
}

fn schedule_compound(
    source: u64,
    kind: CopyKind,
    child_count: usize,
    work: &mut CopyWorklist,
    results: &mut CopyResults,
) {
    let first_result = results.len();
    if child_count == 0 {
        finish_compound(source, kind, first_result, results);
        return;
    }
    work.push(CopyFrame::Resume {
        source,
        kind,
        next_child: 1,
        first_result,
    });
    work.push(CopyFrame::Visit(copy_child_word(source, kind, 0)));
}

fn copy_child_count(source: u64, kind: CopyKind) -> usize {
    match kind {
        CopyKind::Cons => 2,
        // SAFETY: the frame's kind was selected from this live source boxed
        // variant and the root graph cannot change while it is copied.
        CopyKind::Tuple => match unsafe { boxed_ref(source) } {
            Boxed::Tuple(elems) => elems.len(),
            _ => unreachable!("tuple copy frame changed source shape"),
        },
        CopyKind::Map => match unsafe { boxed_ref(source) } {
            Boxed::Map(map) => map.len() * 2,
            _ => unreachable!("map copy frame changed source shape"),
        },
        CopyKind::Fun => match unsafe { boxed_ref(source) } {
            Boxed::Fun(fun) => fun.env.len(),
            _ => unreachable!("fun copy frame changed source shape"),
        },
        CopyKind::NativeRecord => match unsafe { boxed_ref(source) } {
            Boxed::NativeRecord(record) => record.fields.len(),
            _ => unreachable!("native-record copy frame changed source shape"),
        },
    }
}

fn copy_child_word(source: u64, kind: CopyKind, index: usize) -> u64 {
    match kind {
        CopyKind::Cons => {
            // SAFETY: a cons frame is created only from a live cons source.
            let cell = unsafe { cons_ref(source) };
            match index {
                0 => cell.head.raw_word(),
                1 => cell.tail.raw_word(),
                _ => unreachable!("cons has exactly two children"),
            }
        }
        // SAFETY: boxed frame kinds are created only from their corresponding
        // live variants, and `index` is bounded by `copy_child_count`.
        CopyKind::Tuple => match unsafe { boxed_ref(source) } {
            Boxed::Tuple(elems) => elems[index].raw_word(),
            _ => unreachable!("tuple copy frame changed source shape"),
        },
        CopyKind::Map => match unsafe { boxed_ref(source) } {
            Boxed::Map(map) => {
                let (key, value) = &map[index / 2];
                if index.is_multiple_of(2) {
                    key.raw_word()
                } else {
                    value.raw_word()
                }
            }
            _ => unreachable!("map copy frame changed source shape"),
        },
        CopyKind::Fun => match unsafe { boxed_ref(source) } {
            Boxed::Fun(fun) => fun.env[index].raw_word(),
            _ => unreachable!("fun copy frame changed source shape"),
        },
        CopyKind::NativeRecord => match unsafe { boxed_ref(source) } {
            Boxed::NativeRecord(record) => record.fields[index].1.raw_word(),
            _ => unreachable!("native-record copy frame changed source shape"),
        },
    }
}

fn finish_compound(source: u64, kind: CopyKind, first_result: usize, results: &mut CopyResults) {
    let copied_word = match kind {
        CopyKind::Cons => {
            let mut children = results.drain(first_result..);
            let head = children.next().expect("copied cons head");
            let tail = children.next().expect("copied cons tail");
            debug_assert!(children.next().is_none());
            cons_alloc(head, tail)
        }
        CopyKind::Tuple => {
            let elems: TupleElems = results.drain(first_result..).collect();
            boxed_alloc(Boxed::Tuple(elems))
        }
        CopyKind::Map => {
            let mut children = results.drain(first_result..);
            let mut pairs = Vec::with_capacity(copy_child_count(source, kind) / 2);
            while let Some(key) = children.next() {
                let value = children.next().expect("copied map value");
                pairs.push((key, value));
            }
            // Structural copying preserves every key's value and therefore the
            // source map's strict ordering; do not pay to sort it again.
            boxed_alloc(Boxed::Map(SortedMap::from_sorted_unchecked(pairs)))
        }
        CopyKind::Fun => {
            let env = results.drain(first_result..).collect();
            // SAFETY: a fun frame is tied to this live source variant.
            let source_fun = match unsafe { boxed_ref(source) } {
                Boxed::Fun(fun) => fun,
                _ => unreachable!("fun copy frame changed source shape"),
            };
            boxed_alloc(Boxed::Fun(Box::new(FunClosure {
                module: source_fun.module.clone(),
                function: source_fun.function.clone(),
                arity: source_fun.arity,
                fun_label: source_fun.fun_label,
                env,
                index: source_fun.index,
                old_index: source_fun.old_index,
                old_uniq: source_fun.old_uniq,
                new_uniq: source_fun.new_uniq.clone(),
                kind: source_fun.kind,
                creator: source_fun.creator.clone(),
            })))
        }
        CopyKind::NativeRecord => {
            let values: Vec<Term> = results.drain(first_result..).collect();
            // SAFETY: a native-record frame is tied to this live source variant.
            let source_record = match unsafe { boxed_ref(source) } {
                Boxed::NativeRecord(record) => record,
                _ => unreachable!("native-record copy frame changed source shape"),
            };
            let fields = source_record
                .fields
                .iter()
                .zip(values)
                .map(|((name, _), value)| (name.clone(), value))
                .collect();
            boxed_alloc(Boxed::NativeRecord(Box::new(crate::term::NativeRecord {
                module: source_record.module.clone(),
                name: source_record.name.clone(),
                is_exported: source_record.is_exported,
                fields,
            })))
        }
    };
    results.push(Term::from_raw_word(copied_word));
}

/// Clone a payload with no ordinary `Term` children. HAMT nodes are already
/// detached and immutable, so cloning their persistent root is the intended
/// structural share while the caller still creates a fresh outer box.
fn clone_leaf(b: &Boxed) -> Boxed {
    match b {
        Boxed::BigInt(n) => Boxed::BigInt(n.clone()),
        Boxed::Float(v) => Boxed::Float(*v),
        Boxed::Ref(r) => Boxed::Ref(r.clone()),
        Boxed::MagicRef(b) => Boxed::MagicRef(b.clone()),
        Boxed::Port(p) => Boxed::Port(p.clone()),
        Boxed::Resource(r) => Boxed::Resource(r.clone()),
        Boxed::Pid(p) => Boxed::Pid(p.clone()),
        Boxed::HamtMap(hamt) => Boxed::HamtMap(hamt.clone()),
        Boxed::Binary(bytes) => Boxed::Binary(bytes.clone()),
        Boxed::BitBinary(bb) => Boxed::BitBinary(bb.clone()),
        Boxed::MatchContext(context) => Boxed::MatchContext(context.clone()),
        Boxed::Tuple(_) | Boxed::Map(_) | Boxed::Fun(_) | Boxed::NativeRecord(_) => {
            unreachable!("compound reached leaf copier")
        }
    }
}

/// The C4 copying-collector flip's `copy_into` body (C2 component 3, design
/// section 9.4 / SE-5): deep-copy a term word into the CURRENTLY-INSTALLED
/// destination arena, producing an INDEPENDENT term. Under the flip cons
/// `Clone` is a word copy (sharing), so `copy_into` can NOT be `self.clone()` --
/// it must rebuild the cons spine so the copy's cells are arena-resident in the
/// *destination* (`Term::cons` -> `cons_alloc` bumps the installed dest `Region`
/// when this runs inside the `copy_into` scope). This is OTP's `copy_struct`
/// (the size-then-copy `erts_send_message` runs into the receiver's heap).
///
/// - **Immediate:** word copy.
/// - **Cons:** rebuild both children through the explicit frame worklist, then
///   allocate the fresh cell in the destination arena.
/// - **Boxed Tuple / Map / Fun / NativeRecord:** visit interior `Term`s one at a
///   time through the same worklist, then allocate a fresh outer box.
/// - **Boxed HamtMap:** `hamt.clone()` -- a structural share of its OFF-HEAP
///   `Box`-RAII interiors (C1.6 keeps HamtMap interiors off-heap, design section
///   9.9.2); sharing the heap-independent off-heap form across the boundary is
///   sound, the same property ETS relies on (section 9.9.6).
/// - **Other boxed** (no ordinary `Term` interior): Arc bump or value copy into
///   a fresh outer box.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub(crate) fn deep_copy_word(w: u64) -> u64 {
    copy_tree_word(w)
}

// OTP uses `ERL_ONHEAP_BITS_LIMIT` to copy small extracted bitstrings and
// retain shared backing for larger sub-bitstrings. `BinaryData` and
// `BitBinary` record that distinction; term copying clones their windows and
// shared owners.

/// Deep-clone a boxed payload. Mirrors the pre-N3 per-variant `Clone`: the
/// `Arc`-backed payloads (`Binary`, `BitBinary`, `Resource`) clone their `Arc` header
/// (refcount bump), everything else deep-clones its owned value.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
fn clone_boxed(b: &Boxed) -> Boxed {
    match b {
        Boxed::BigInt(n) => Boxed::BigInt(n.clone()),
        Boxed::Float(v) => Boxed::Float(*v),
        Boxed::Ref(r) => Boxed::Ref(r.clone()),
        // The `Ref` identity deep-clones; the payload is an `Arc` refcount bump.
        Boxed::MagicRef(b) => Boxed::MagicRef(b.clone()),
        Boxed::Fun(c) => Boxed::Fun(c.clone()),
        Boxed::Port(p) => Boxed::Port(p.clone()),
        Boxed::Resource(r) => Boxed::Resource(r.clone()),
        Boxed::Pid(p) => Boxed::Pid(p.clone()),
        Boxed::Tuple(elems) => Boxed::Tuple(elems.clone()),
        Boxed::Map(sm) => Boxed::Map(sm.clone()),
        Boxed::HamtMap(hamt) => Boxed::HamtMap(hamt.clone()),
        Boxed::Binary(bytes) => Boxed::Binary(bytes.clone()),
        Boxed::BitBinary(bb) => Boxed::BitBinary(bb.clone()),
        Boxed::MatchContext(c) => Boxed::MatchContext(c.clone()),
        Boxed::NativeRecord(rec) => Boxed::NativeRecord(rec.clone()),
    }
}

// ---------------------------------------------------------------------------
// Projection facade (safe; the unsafe deref is discharged internally).
// ---------------------------------------------------------------------------

/// Resolve an immediate atom word's registry index to its immortal `&'static
/// AtomIndex`. Split out and marked `#[inline(never)]` so the atom-registry
/// segment lookup does NOT inline into `view` / `view_mut` / `into_owned`.
///
/// Inlining it inflated those projections' prologues -- the lookup holds the
/// registry pointer live across its `OnceLock` reads, forcing extra
/// callee-saved spills (`push r14/r15/rbx`) that EVERY projection call pays,
/// including the cons/int paths that never touch an atom. That taxed the
/// atom-free interpreter hot loop (the sieve control regression). Out-of-line,
/// the projections keep their spill-free prologue and the atom arm is a single
/// call; the atom word carries a canonical interned index, so the lookup always
/// resolves (the `expect` is an invariant guard, never a runtime branch cost on
/// the non-atom paths).
#[inline(never)]
fn resolve_atom_ref(index: u32) -> &'static crate::AtomIndex {
    crate::atom_registry::resolve(index)
        .expect("immediate atom word carries an interned registry index")
        .atom_index()
}

/// Owned-`AtomIndex` sibling of [`resolve_atom_ref`], for the by-value
/// projections (`view_mut` / `into_owned`). Also `#[inline(never)]` for the same
/// prologue reason.
#[inline(never)]
fn resolve_atom_owned(index: u32) -> crate::AtomIndex {
    resolve_atom_ref(index).clone()
}

/// Project a borrowed `Term` word as a [`ReprView`]. SAFE: the unsafe deref is
/// internal; the returned borrow is tied to the input `Term`'s lifetime.
pub(crate) fn view(t: &Term) -> ReprView<'_> {
    let w = t.raw_word();
    match classify(w) {
        Tag::Small(n) => ReprView::Int(n),
        // Immediate atom: recover the canonical `&'static AtomIndex` from the
        // immortal registry (Wall 1 -- the `&'static` coerces to `&'a`, so the
        // ~320 `ReprView::Atom(a)` match sites keep borrowing a real
        // `&AtomIndex` with zero churn). Out-of-line so it does not inflate this
        // hot projection's prologue (see [`resolve_atom_ref`]).
        Tag::Atom(index) => ReprView::Atom(resolve_atom_ref(index)),
        Tag::Nil => ReprView::Nil,
        Tag::NonValue => ReprView::NonValue,
        Tag::Cons => {
            // SAFETY: `w` is a live cons word owned by `t`; the borrow is tied
            // to `t`'s lifetime and does not outlive it.
            let cell = unsafe { cons_ref(w) };
            ReprView::Cons(&cell.head, &cell.tail)
        }
        Tag::Boxed => {
            // SAFETY: `w` is a live boxed word owned by `t`; the borrow is tied
            // to `t`'s lifetime and does not outlive it.
            match unsafe { boxed_ref(w) } {
                Boxed::BigInt(n) => ReprView::BigInt(n),
                Boxed::Float(v) => ReprView::Float(*v),
                Boxed::Ref(r) => ReprView::Ref(r),
                // A magic ref projects as an ordinary ref: is_reference-true,
                // ref-ordered, ref-printed. Only `Term::magic_payload` sees the
                // program.
                Boxed::MagicRef(b) => ReprView::Ref(&b.0),
                Boxed::Fun(c) => ReprView::Fun(c),
                Boxed::Port(p) => ReprView::Port(p),
                Boxed::Resource(r) => ReprView::Resource(r),
                Boxed::Pid(p) => ReprView::Pid(p),
                Boxed::Tuple(elems) => ReprView::Tuple(elems),
                Boxed::Map(sm) => ReprView::Map(sm),
                Boxed::HamtMap(hamt) => ReprView::HamtMap(&hamt.map),
                Boxed::Binary(bytes) => ReprView::Binary(bytes.as_slice()),
                // The private backing window projects only its value bytes.
                Boxed::BitBinary(bb) => ReprView::BitBinary(bb),
                Boxed::MatchContext(c) => ReprView::MatchContext(c),
                Boxed::NativeRecord(rec) => ReprView::NativeRecord(rec),
            }
        }
    }
}

/// Borrow the opaque magic payload of a MAGIC-ref word, or `None` for any other
/// shape (including an ordinary boxed `Ref`). SAFE: the unsafe deref is internal
/// and the borrow is tied to `t`'s lifetime.
pub(crate) fn magic_payload(t: &Term) -> Option<&crate::MagicPayload> {
    let w = t.raw_word();
    match classify(w) {
        // SAFETY: `w` is a live boxed word owned by `t`; the borrow does not
        // outlive `t`.
        Tag::Boxed => match unsafe { boxed_ref(w) } {
            Boxed::MagicRef(b) => Some(&b.1),
            _ => None,
        },
        _ => None,
    }
}

/// Borrow the private shared HAMT storage behind a large-map term.
pub(crate) fn hamt_storage(t: &Term) -> Option<&std::sync::Arc<HamtMapStorage>> {
    let w = t.raw_word();
    match classify(w) {
        // SAFETY: `w` is a live boxed word owned by `t`; the borrow is tied to
        // `t` and the variant check prevents a mismatched projection.
        Tag::Boxed => match unsafe { boxed_ref(w) } {
            Boxed::HamtMap(storage) => Some(storage),
            _ => None,
        },
        _ => None,
    }
}

/// C9 cross-process leak diagnostic (DREAMVM_GC_LEAK_POISON tooling): walk a
/// term's transitive cons+boxed closure reading RAW words, and return `true` if
/// any reachable cons head/tail word is the `Slab::drop` poison sentinel
/// (`0xC8C8_C8C8_C8C8_C8C3`). Unlike [`view`], this never dereferences a poison
/// word as a structured cell -- it checks each word BEFORE recursing -- so it can
/// be called on a possibly-corrupted term without itself panicking. Used at the
/// inter-process delivery boundaries to pinpoint WHICH path landed a foreign,
/// already-reclaimed (poisoned + leaked) cons pointer in a receiver.
///
/// Cons cells are read via `cons_ref`; boxed interiors (Tuple / Map / Fun /
/// HamtMap) are walked for their interior `Term` slots. A cycle is impossible in
/// well-formed BEAM terms; a `seen` set bounds a corrupt graph defensively.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub(crate) fn contains_poison_word(t: &Term) -> bool {
    const POISON: u64 = 0xC8C8_C8C8_C8C8_C8C3;
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut work: Vec<u64> = vec![t.raw_word()];
    while let Some(w) = work.pop() {
        if w == POISON {
            return true;
        }
        match w & TAG_MASK {
            TAG_CONS => {
                let addr = cons_addr(w);
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: `w` is a cons-tagged word; we read its two raw words
                // and re-check them for poison on the next loop iteration before
                // any further deref.
                let cell = unsafe { cons_ref(w) };
                work.push(cell.head.raw_word());
                work.push(cell.tail.raw_word());
            }
            TAG_BOXED => {
                let addr = boxed_addr(w);
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: `w` is a boxed-tagged word; borrow its payload and
                // enqueue interior `Term` slots' raw words.
                match unsafe { boxed_ref(w) } {
                    Boxed::Tuple(elems) => work.extend(elems.iter().map(Term::raw_word)),
                    Boxed::Map(sm) => {
                        for (k, v) in sm.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    Boxed::Fun(c) => work.extend(c.env.iter().map(Term::raw_word)),
                    Boxed::NativeRecord(rec) => {
                        work.extend(rec.fields.iter().map(|(_, v)| v.raw_word()))
                    }
                    Boxed::HamtMap(hamt) => {
                        for (k, v) in hamt.map.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    // These payloads contain identities, byte storage, numeric
                    // values, an opaque type-erased program, or a binary match
                    // cursor. None contains a nested `Term` slot.
                    Boxed::BigInt(_)
                    | Boxed::Float(_)
                    | Boxed::Ref(_)
                    | Boxed::MagicRef(_)
                    | Boxed::Port(_)
                    | Boxed::Resource(_)
                    | Boxed::Pid(_)
                    | Boxed::Binary(_)
                    | Boxed::BitBinary(_)
                    | Boxed::MatchContext(_) => {}
                }
            }
            _ => {} // immediate: inert.
        }
    }
    false
}

/// C9 cross-process leak diagnostic: walk a term's transitive cons closure and
/// return the first cons cell that is a dangling cross-process pointer relative
/// to `self_id` -- either a LIVE region owned by another process, or an
/// already-freed region. Returns `(owner, freed, cons_addr)`. `None` when every
/// cons is owned by `self_id`'s live region or uses detached storage.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub(crate) fn first_foreign_cons(t: &Term, self_id: u64) -> Option<(u64, bool, usize)> {
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut work: Vec<u64> = vec![t.raw_word()];
    while let Some(w) = work.pop() {
        match w & TAG_MASK {
            TAG_CONS => {
                let addr = cons_addr(w);
                if !seen.insert(addr) {
                    continue;
                }
                if let Some((owner, freed)) = crate::arena::addr_foreign_owner(addr, self_id) {
                    return Some((owner, freed, addr));
                }
                // SAFETY: `w` is a cons-tagged word; borrow its cell read-only.
                let cell = unsafe { cons_ref(w) };
                work.push(cell.head.raw_word());
                work.push(cell.tail.raw_word());
            }
            TAG_BOXED => {
                let addr = boxed_addr(w);
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: `w` is a boxed-tagged word; borrow its payload.
                match unsafe { boxed_ref(w) } {
                    Boxed::Tuple(elems) => work.extend(elems.iter().map(Term::raw_word)),
                    Boxed::Map(sm) => {
                        for (k, v) in sm.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    Boxed::Fun(c) => work.extend(c.env.iter().map(Term::raw_word)),
                    Boxed::NativeRecord(rec) => {
                        work.extend(rec.fields.iter().map(|(_, v)| v.raw_word()))
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

/// Store-site off-heap invariant checker: walk a term's transitive cons+boxed
/// closure and return the address of the first cell that is resident in a
/// registered young `Region` (live or freed) -- i.e. a process-collectable arena
/// cell that has NO business in a table / persistent_term store. `None` when the
/// term has no registered arena cells, which is the invariant every ETS /
/// `persistent_term` write must uphold (via `copy_into(off_heap)`).
///
/// Two signals make a cell collectable: it is owned by the currently-installed
/// process arena ([`crate::arena::addr_in_current_arena`], the registry-free
/// signal that arms the checker in every debug/test build), or it falls in a
/// range the `DREAMVM_GC_LEAK_POISON` cross-process registry recorded
/// ([`crate::arena::addr_in_registered_region`], which also catches a foreign or
/// already-freed region under the diagnostic). The walk never runs on the cons
/// hot path: callers gate on `cfg!(debug_assertions) || leak_poison_enabled()`.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[inline]
fn cell_is_arena_resident(addr: usize) -> bool {
    crate::arena::addr_in_current_arena(addr) || crate::arena::addr_in_registered_region(addr)
}

/// See [`cell_is_arena_resident`] for the two collectable-cell signals consulted.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub(crate) fn first_arena_resident(t: &Term) -> Option<usize> {
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut work: Vec<u64> = vec![t.raw_word()];
    while let Some(w) = work.pop() {
        match w & TAG_MASK {
            TAG_CONS => {
                let addr = cons_addr(w);
                if !seen.insert(addr) {
                    continue;
                }
                if cell_is_arena_resident(addr) {
                    return Some(addr);
                }
                // SAFETY: `w` is a cons-tagged word; borrow its cell read-only.
                let cell = unsafe { cons_ref(w) };
                work.push(cell.head.raw_word());
                work.push(cell.tail.raw_word());
            }
            TAG_BOXED => {
                let addr = boxed_addr(w);
                if !seen.insert(addr) {
                    continue;
                }
                if cell_is_arena_resident(addr) {
                    return Some(addr);
                }
                // SAFETY: `w` is a boxed-tagged word; borrow its payload.
                match unsafe { boxed_ref(w) } {
                    Boxed::Tuple(elems) => work.extend(elems.iter().map(Term::raw_word)),
                    Boxed::Map(sm) => {
                        for (k, v) in sm.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    Boxed::Fun(c) => work.extend(c.env.iter().map(Term::raw_word)),
                    Boxed::HamtMap(hamt) => {
                        for (k, v) in hamt.map.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

/// Return the first heap word whose ownership is not detached and atomic.
/// Unlike the region-range diagnostic above, this is a representation-level
/// certificate: every reachable cons must carry the shared-cell flag and every
/// reachable box must carry the atomic-box flag.
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub(crate) fn first_non_detached_storage(t: &Term) -> Option<(usize, &'static str)> {
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut work: Vec<u64> = vec![t.raw_word()];
    while let Some(w) = work.pop() {
        match w & TAG_MASK {
            TAG_CONS => {
                let addr = cons_addr(w);
                if !cons_is_shared(w) {
                    return Some((addr, "process-arena cons"));
                }
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: `w` is a live cons word borrowed for this traversal.
                let cell = unsafe { cons_ref(w) };
                work.push(cell.head.raw_word());
                work.push(cell.tail.raw_word());
            }
            TAG_BOXED => {
                let addr = boxed_addr(w);
                if !boxed_is_atomic(w) {
                    return Some((addr, "process-local box"));
                }
                if !seen.insert(addr) {
                    continue;
                }
                // SAFETY: `w` is a live boxed word borrowed for this traversal.
                match unsafe { boxed_ref(w) } {
                    Boxed::Tuple(elems) => work.extend(elems.iter().map(Term::raw_word)),
                    Boxed::Map(sm) => {
                        for (k, v) in sm.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    Boxed::Fun(c) => work.extend(c.env.iter().map(Term::raw_word)),
                    Boxed::NativeRecord(rec) => {
                        work.extend(rec.fields.iter().map(|(_, v)| v.raw_word()));
                    }
                    Boxed::HamtMap(hamt) => {
                        for (k, v) in hamt.map.iter() {
                            work.push(k.raw_word());
                            work.push(v.raw_word());
                        }
                    }
                    // `MagicRef`'s payload is an opaque `Arc<dyn Any>` and a
                    // match context holds only shared bytes plus bit offsets.
                    // The remaining arms likewise contain no nested `Term`.
                    Boxed::BigInt(_)
                    | Boxed::Float(_)
                    | Boxed::Ref(_)
                    | Boxed::MagicRef(_)
                    | Boxed::Port(_)
                    | Boxed::Resource(_)
                    | Boxed::Pid(_)
                    | Boxed::Binary(_)
                    | Boxed::BitBinary(_)
                    | Boxed::MatchContext(_) => {}
                }
            }
            _ => {}
        }
    }
    None
}

/// Project a mutably-borrowed `Term` word as a [`ReprViewMut`]. SAFE: the
/// unsafe deref is internal; the unique borrow is tied to `t`.
pub(crate) fn view_mut(t: &mut Term) -> ReprViewMut<'_> {
    let w = t.raw_word();
    match classify(w) {
        Tag::Small(n) => ReprViewMut::Int(n),
        // Immediate atom: no in-place mutable payload exists (like `Int`, it is
        // a bare word), so project the canonical `AtomIndex` by value.
        Tag::Atom(index) => ReprViewMut::Atom(resolve_atom_owned(index)),
        Tag::Nil => ReprViewMut::Nil,
        Tag::NonValue => ReprViewMut::NonValue,
        Tag::Cons => {
            // SAFETY: `w` is a live cons word uniquely owned via `&mut t`.
            let cell = unsafe { cons_mut(w) };
            ReprViewMut::Cons(&mut cell.head, &mut cell.tail)
        }
        Tag::Boxed => {
            // SAFETY: `w` is a live boxed word uniquely owned via `&mut t`.
            match unsafe { boxed_mut(w) } {
                Boxed::BigInt(n) => ReprViewMut::BigInt(n),
                Boxed::Float(v) => ReprViewMut::Float(*v),
                Boxed::Ref(r) => ReprViewMut::Ref(r),
                // A magic ref mutably-projects as an ordinary ref (the payload
                // is opaque to the projection surface).
                Boxed::MagicRef(b) => ReprViewMut::Ref(&mut b.0),
                Boxed::Fun(c) => ReprViewMut::Fun(c),
                Boxed::Port(p) => ReprViewMut::Port(p),
                Boxed::Resource(r) => ReprViewMut::Resource(r),
                Boxed::Pid(p) => ReprViewMut::Pid(p),
                Boxed::Tuple(elems) => ReprViewMut::Tuple(elems),
                Boxed::Map(sm) => ReprViewMut::Map(sm),
                Boxed::HamtMap(hamt) => ReprViewMut::HamtMap(&hamt.map),
                Boxed::Binary(bytes) => ReprViewMut::Binary(bytes.as_slice()),
                Boxed::BitBinary(bb) => ReprViewMut::BitBinary(bb),
                Boxed::MatchContext(c) => ReprViewMut::MatchContext(c),
                Boxed::NativeRecord(rec) => ReprViewMut::NativeRecord(rec),
            }
        }
    }
}

/// Consume a `Term`, projecting it as an owned [`ReprOwned`]. SAFE: the unsafe
/// take is internal; `t` is forgotten so its `Drop` does not double-free.
pub(crate) fn into_owned(t: Term) -> ReprOwned {
    let w = t.into_raw_forget();
    #[cfg(feature = "test-observability")]
    if !is_heap_word(w) {
        crate::storage_observation::record_drop_action(
            crate::storage_observation::TermDropAction::ImmediateNoop,
        );
    }
    match classify(w) {
        Tag::Small(n) => ReprOwned::Int(n),
        // Immediate atom: no boxed payload to take; clone the canonical
        // `AtomIndex` out of the immortal registry.
        Tag::Atom(index) => ReprOwned::Atom(resolve_atom_owned(index)),
        Tag::Nil => ReprOwned::Nil,
        Tag::NonValue => ReprOwned::NonValue,
        Tag::Cons => {
            // SAFETY: `w` is a live cons word; `t` was forgotten so we are the
            // sole owner. `cons_take` frees it exactly once.
            let (head, tail) = unsafe { cons_take(w) };
            ReprOwned::Cons(head, tail)
        }
        Tag::Boxed => {
            // SAFETY: `w` is a live boxed word; `t` was forgotten so we are the
            // sole owner. `boxed_take` frees it exactly once.
            match unsafe { boxed_take(w) } {
                Boxed::BigInt(n) => ReprOwned::BigInt(n),
                Boxed::Float(v) => ReprOwned::Float(v),
                Boxed::Ref(r) => ReprOwned::Ref(r),
                // Consuming a magic ref by value yields its ref identity; the
                // opaque program is dropped (no owned `ReprOwned` arm carries
                // it -- consumers that need the program use `magic_payload`).
                Boxed::MagicRef(b) => {
                    let (r, _) = *b;
                    ReprOwned::Ref(r)
                }
                Boxed::Fun(c) => ReprOwned::Fun(*c),
                Boxed::Port(p) => ReprOwned::Port(p),
                Boxed::Resource(r) => ReprOwned::Resource(r),
                Boxed::Pid(p) => ReprOwned::Pid(p),
                Boxed::Tuple(elems) => ReprOwned::Tuple(elems.into_vec()),
                Boxed::Map(sm) => ReprOwned::Map(sm),
                Boxed::HamtMap(hamt) => ReprOwned::HamtMap(hamt.map.clone()),
                // `ReprOwned` promises owned bytes, so this edge materializes a
                // Vec. Borrowed views and match contexts keep the shared Arc.
                Boxed::Binary(bytes) => ReprOwned::Binary(bytes.as_slice().to_vec()),
                Boxed::BitBinary(bb) => ReprOwned::BitBinary(bb),
                Boxed::MatchContext(c) => ReprOwned::MatchContext(c),
                Boxed::NativeRecord(rec) => ReprOwned::NativeRecord(*rec),
            }
        }
    }
}

#[cfg(test)]
mod tests {

    /// A copy must carry the SOURCE's internal sharing over, not unfold it.
    ///
    /// `mk(n)` is `n` cells as a graph and `2^n` as a tree, so a copy that
    /// rebuilds every occurrence is exponential in `n`. That is what made
    /// `maps:put/3` into a large map -- which detaches its value on every
    /// insert -- exhaust memory on a value that OTP stores as a pointer.
    ///
    /// Depth 24 is chosen to be decisive: unfolding it is 16 million cells,
    /// which does not complete in a unit test, so a regression here fails by
    /// hanging or dying rather than by a subtle assertion.
    ///
    /// Only meaningful where sharing is representable. In the
    /// independently-owned configurations a `Term` owns its whole subtree by
    /// construction, so there is nothing to preserve and nothing to assert.
    #[test]
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    fn copying_preserves_internal_sharing() {
        fn mk(depth: u32) -> Term {
            if depth == 0 {
                return Term::nil();
            }
            let child = mk(depth - 1);
            Term::tuple(vec![child.clone(), child])
        }

        let source = mk(24);
        let copy = {
            let mut dest = crate::Arena::off_heap();
            source.copy_into(&mut dest)
        };

        // The copy is independent of the source: no word in it may point back.
        assert_ne!(
            copy.raw_word(),
            source.raw_word(),
            "copy_into must produce a fresh root, not alias the source"
        );

        // ...and both of the root's children are the SAME copied node, which
        // is the sharing that was being lost.
        let ReprView::Tuple(elems) = copy.view() else {
            panic!("copied a tuple, expected a tuple back");
        };
        assert_eq!(elems.len(), 2);
        assert_eq!(
            elems[0].raw_word(),
            elems[1].raw_word(),
            "both children came from one source node, so the copy must share \
             one node rather than holding two independent expansions"
        );
    }
    use super::*;
    use std::any::Any;
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DEEP_COPY_DEPTH: usize = 20_000;
    const DEEP_DROP_DEPTH: usize = 100_000;

    thread_local! {
        /// Initialized before the drop worklist in the teardown-order test, so
        /// this term's destructor runs after any later-initialized destructible
        /// TLS state would already be unavailable.
        static TLS_OWNED_TERM: RefCell<Option<Term>> = const { RefCell::new(None) };
    }

    struct CountedDrop(Arc<AtomicUsize>);

    impl Drop for CountedDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl crate::ErasedResource for CountedDrop {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    struct PanickingDrop;

    impl Drop for PanickingDrop {
        fn drop(&mut self) {
            panic!("intentional resource drop panic");
        }
    }

    impl crate::ErasedResource for PanickingDrop {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn run_on_small_stack(name: &str, f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .name(name.to_owned())
            .stack_size(256 * 1024)
            .spawn(f)
            .expect("spawn deep-drop test thread")
            .join()
            .expect("deep-drop test thread must not panic");
    }

    fn test_atom(name: &str) -> crate::AtomIndex {
        crate::AtomIndex::pack(name.parse().expect("valid atom"), 0, 0)
    }

    fn test_match_context() -> Term {
        Term::match_context(BinaryMatchContext::from_bytes(Arc::from([
            0x01, 0x02, 0x03, 0x04,
        ])))
    }

    fn match_context_payload_addr(term: &Term) -> usize {
        std::ptr::from_ref(
            term.as_match_context()
                .expect("term remains a match context"),
        )
        .addr()
    }

    #[test]
    fn match_context_unique_projection_preserves_word_and_payload() {
        let mut term = test_match_context();
        let word = term.raw_word();
        let payload = match_context_payload_addr(&term);

        {
            let context = term
                .match_context_mut_unique()
                .expect("fresh match context is uniquely owned");
            assert_eq!(std::ptr::from_ref(&*context).addr(), payload);
            context.set_bit_pos(16).expect("position is within input");
        }

        assert_eq!(term.raw_word(), word);
        assert_eq!(match_context_payload_addr(&term), payload);
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 16);
    }

    #[test]
    fn match_context_unique_projection_rejects_other_tags_and_variants() {
        let mut immediate = Term::int(1);
        let immediate_word = immediate.raw_word();
        assert!(immediate.match_context_mut_unique().is_none());
        assert_eq!(immediate.raw_word(), immediate_word);

        let mut tuple = Term::tuple(vec![Term::int(1)]);
        let tuple_word = tuple.raw_word();
        assert!(tuple.match_context_mut_unique().is_none());
        assert_eq!(tuple.raw_word(), tuple_word);
    }

    #[test]
    fn match_context_unique_projection_leaves_generic_copy_isolation_unchanged() {
        let source = test_match_context();
        let mut updated = source.clone();

        updated
            .as_match_context_mut()
            .expect("clone remains a match context")
            .set_bit_pos(32)
            .expect("position is within input");

        assert_eq!(source.as_match_context().unwrap().bit_pos(), 0);
        assert_eq!(updated.as_match_context().unwrap().bit_pos(), 32);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn match_context_unique_projection_requires_unique_rc_ownership() {
        let mut term = test_match_context();
        assert!(!boxed_is_atomic(term.raw_word()));
        let word = term.raw_word();
        let payload = match_context_payload_addr(&term);
        let sibling = term.clone();

        assert!(term.match_context_mut_unique().is_none());
        assert_eq!(term.raw_word(), word);
        assert_eq!(sibling.raw_word(), word);
        assert_eq!(match_context_payload_addr(&term), payload);
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 0);
        assert_eq!(sibling.as_match_context().unwrap().bit_pos(), 0);

        drop(sibling);
        term.match_context_mut_unique()
            .expect("dropping the sibling restores unique ownership")
            .set_bit_pos(8)
            .expect("position is within input");
        assert_eq!(term.raw_word(), word);
        assert_eq!(match_context_payload_addr(&term), payload);
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 8);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn match_context_unique_projection_requires_unique_arc_ownership() {
        let mut term = with_shared_boxes(test_match_context);
        assert!(boxed_is_atomic(term.raw_word()));
        let word = term.raw_word();
        let payload = match_context_payload_addr(&term);
        let sibling = term.clone();

        assert!(term.match_context_mut_unique().is_none());
        assert_eq!(term.raw_word(), word);
        assert_eq!(sibling.raw_word(), word);
        assert_eq!(match_context_payload_addr(&term), payload);
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 0);
        assert_eq!(sibling.as_match_context().unwrap().bit_pos(), 0);

        drop(sibling);
        term.match_context_mut_unique()
            .expect("dropping the sibling restores unique ownership")
            .set_bit_pos(8)
            .expect("position is within input");
        assert_eq!(term.raw_word(), word);
        assert_eq!(match_context_payload_addr(&term), payload);
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 8);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn match_context_unique_projection_rejects_an_rc_weak_owner() {
        let mut term = test_match_context();
        let word = term.raw_word();
        assert!(!boxed_is_atomic(word));
        // SAFETY: `word` names the live `Rc<Boxed>` allocation owned by
        // `term`. The temporary reconstructed handle is not dropped, so it
        // leaves that strong ownership encoded in `term` unchanged.
        let owner = std::mem::ManuallyDrop::new(unsafe {
            std::rc::Rc::from_raw(boxed_ptr(word) as *const Boxed)
        });
        let weak = std::rc::Rc::downgrade(&owner);

        assert!(term.match_context_mut_unique().is_none());
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 0);
        drop(weak);
        // Consume the wrapper without decrementing the strong token that the
        // raw term word continues to own.
        std::mem::forget(std::mem::ManuallyDrop::into_inner(owner));
        term.match_context_mut_unique()
            .expect("dropping the weak owner restores exclusive ownership")
            .set_bit_pos(8)
            .expect("position is within input");
        assert_eq!(term.raw_word(), word);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn match_context_unique_projection_rejects_an_arc_weak_owner() {
        let mut term = with_shared_boxes(test_match_context);
        let word = term.raw_word();
        assert!(boxed_is_atomic(word));
        // SAFETY: `word` names the live `Arc<Boxed>` allocation owned by
        // `term`. The temporary reconstructed handle is not dropped, so it
        // leaves that strong ownership encoded in `term` unchanged.
        let owner = std::mem::ManuallyDrop::new(unsafe {
            std::sync::Arc::from_raw(boxed_ptr(word) as *const Boxed)
        });
        let weak = std::sync::Arc::downgrade(&owner);

        assert!(term.match_context_mut_unique().is_none());
        assert_eq!(term.as_match_context().unwrap().bit_pos(), 0);
        drop(weak);
        // Consume the wrapper without decrementing the strong token that the
        // raw term word continues to own.
        std::mem::forget(std::mem::ManuallyDrop::into_inner(owner));
        term.match_context_mut_unique()
            .expect("dropping the weak owner restores exclusive ownership")
            .set_bit_pos(8)
            .expect("position is within input");
        assert_eq!(term.raw_word(), word);
    }

    fn wrapping_fun(value: Term) -> Term {
        Term::fun(crate::FunClosure {
            module: test_atom("deep_drop"),
            function: test_atom("wrapper"),
            arity: 0,
            fun_label: 0,
            env: vec![value],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: crate::FunKind::Local,
            creator: None,
        })
    }

    fn deeply_mixed_boxed_term_from(mut term: Term, depth: usize) -> Term {
        let field = test_atom("value");
        for level in 0..depth {
            term = match level % 4 {
                0 => Term::tuple(vec![term]),
                1 => Term::map_from_pairs(vec![(Term::int(0), term)]),
                2 => wrapping_fun(term),
                3 => Term::native_record(crate::NativeRecord {
                    module: test_atom("deep_drop"),
                    name: test_atom("wrapper"),
                    is_exported: false,
                    fields: vec![(field.clone(), term)],
                }),
                _ => unreachable!(),
            };
        }
        // Keep one real HAMT parent in the destruction graph without making
        // this Drop test perform an off-heap HAMT detach every fifth level
        // under the arena feature. The single detach remains a linear walk of
        // the complete deep value and the final drop still enters that value
        // through immutable HAMT storage.
        Term::hamt_map(std::iter::once((Term::int(0), term)).collect())
    }

    fn deeply_mixed_boxed_term(depth: usize) -> Term {
        deeply_mixed_boxed_term_from(Term::int(0), depth)
    }

    fn counted_resource(counter: &Arc<AtomicUsize>) -> Term {
        let erased: Arc<dyn crate::ErasedResource> = Arc::new(CountedDrop(Arc::clone(counter)));
        Term::resource(crate::ResourceRef::from_erased(erased, "test::CountedDrop"))
    }

    fn deeply_copyable_compound(mut term: Term, depth: usize) -> Term {
        let field = test_atom("value");
        for level in 0..depth {
            term = match level % 4 {
                0 => Term::tuple(vec![term]),
                1 => Term::map_from_pairs(vec![(Term::int(0), term)]),
                2 => wrapping_fun(term),
                3 => Term::native_record(crate::NativeRecord {
                    module: test_atom("deep_copy"),
                    name: test_atom("wrapper"),
                    is_exported: false,
                    fields: vec![(field.clone(), term)],
                }),
                _ => unreachable!(),
            };
        }
        term
    }

    fn assert_unary_tuple_depth(mut term: &Term, depth: usize) {
        for _ in 0..depth {
            let ReprView::Tuple(elements) = term.view() else {
                panic!("expected unary tuple while walking copied term")
            };
            assert_eq!(elements.len(), 1);
            term = &elements[0];
        }
        assert_eq!(term.as_int(), Some(0));
    }

    fn assert_mixed_copy_depth(mut term: &Term, depth: usize) {
        for level in (0..depth).rev() {
            term = match level % 4 {
                0 => {
                    let ReprView::Tuple(elements) = term.view() else {
                        panic!("expected tuple at mixed copy level {level}")
                    };
                    &elements[0]
                }
                1 => {
                    let ReprView::Map(map) = term.view() else {
                        panic!("expected flat map at mixed copy level {level}")
                    };
                    &map[0].1
                }
                2 => {
                    let ReprView::Fun(fun) = term.view() else {
                        panic!("expected fun at mixed copy level {level}")
                    };
                    &fun.env[0]
                }
                3 => {
                    let ReprView::NativeRecord(record) = term.view() else {
                        panic!("expected native record at mixed copy level {level}")
                    };
                    &record.fields[0].1
                }
                _ => unreachable!(),
            };
        }
        assert_eq!(term.as_int(), Some(0));
    }

    fn test_reference() -> crate::Ref {
        let node = "copy@dreamvm".parse().expect("valid node atom");
        crate::Ref::external(erly_symbols::Ref::new(node, 0, &[1, 2, 3]).expect("valid ref"))
    }

    #[test]
    fn clone_and_copy_into_deep_unary_tuples_on_a_small_stack() {
        run_on_small_stack("deep-unary-tuple-copy", || {
            let mut source = Term::int(0);
            for _ in 0..DEEP_COPY_DEPTH {
                source = Term::tuple(vec![source]);
            }

            let cloned = source.clone();
            #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
            assert_eq!(cloned.raw_word(), source.raw_word());
            #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
            assert_ne!(cloned.raw_word(), source.raw_word());
            assert_unary_tuple_depth(&cloned, DEEP_COPY_DEPTH);

            let copied = source.copy_into(&mut crate::Arena::off_heap());
            assert_ne!(copied.raw_word(), source.raw_word());
            assert_unary_tuple_depth(&copied, DEEP_COPY_DEPTH);
        });
    }

    #[test]
    fn clone_and_copy_deep_list_head_and_improper_tail_on_a_small_stack() {
        run_on_small_stack("deep-list-parts-copy", || {
            let mut head = Term::int(0);
            let mut tail = Term::int(0);
            for _ in 0..DEEP_COPY_DEPTH {
                head = Term::tuple(vec![head]);
                tail = Term::tuple(vec![tail]);
            }
            let source = Term::cons(head, tail);

            let cloned = source.clone();
            let (cloned_head, cloned_tail) = cloned.as_cons().expect("copied cons");
            assert_unary_tuple_depth(cloned_head, DEEP_COPY_DEPTH);
            assert_unary_tuple_depth(cloned_tail, DEEP_COPY_DEPTH);

            let copied = source.copy_into(&mut crate::Arena::off_heap());
            let (copied_head, copied_tail) = copied.as_cons().expect("copied cons");
            assert_unary_tuple_depth(copied_head, DEEP_COPY_DEPTH);
            assert_unary_tuple_depth(copied_tail, DEEP_COPY_DEPTH);
        });
    }

    #[test]
    fn clone_and_copy_mixed_compounds_on_a_small_stack() {
        run_on_small_stack("deep-mixed-copy", || {
            let source = deeply_copyable_compound(Term::int(0), DEEP_COPY_DEPTH);
            let cloned = source.clone();
            assert_mixed_copy_depth(&cloned, DEEP_COPY_DEPTH);

            let copied = source.copy_into(&mut crate::Arena::off_heap());
            assert_mixed_copy_depth(&copied, DEEP_COPY_DEPTH);
        });
    }

    #[test]
    fn copied_resources_and_magic_refs_keep_the_same_inner_identity() {
        let resource_drops = Arc::new(AtomicUsize::new(0));
        let resource = counted_resource(&resource_drops);
        let original_resource = resource.as_resource().expect("resource term").clone();

        let magic_drops = Arc::new(AtomicUsize::new(0));
        let program = Arc::new(CountedDrop(Arc::clone(&magic_drops)));
        let magic = Term::magic_reference(
            test_reference(),
            crate::MagicPayload::new(Arc::clone(&program)),
        );
        let source = Term::tuple(vec![resource, magic]);
        let cloned = source.clone();
        let copied = source.copy_into(&mut crate::Arena::off_heap());

        for term in [&cloned, &copied] {
            let ReprView::Tuple(elements) = term.view() else {
                panic!("copied resource fixture must remain a tuple")
            };
            assert!(
                original_resource.ptr_eq(elements[0].as_resource().expect("copied resource term"))
            );
            assert_eq!(
                elements[1].as_reference(),
                source.as_tuple().unwrap()[1].as_reference()
            );
            let copied_program = elements[1]
                .magic_payload()
                .expect("copied magic payload")
                .downcast_arc::<CountedDrop>()
                .expect("copied payload type");
            assert!(Arc::ptr_eq(&program, &copied_program));
        }

        drop(original_resource);
        drop(program);
        drop(source);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
        drop(cloned);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
        drop(copied);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn copy_into_keeps_hamt_nodes_shared_behind_a_fresh_outer_box() {
        let source = Term::hamt_map(
            (0..64)
                .map(|value| (Term::int(value), Term::int(value * 2)))
                .collect(),
        );
        let copied = source.copy_into(&mut crate::Arena::off_heap());
        assert_ne!(source.raw_word(), copied.raw_word());
        let (ReprView::HamtMap(source_hamt), ReprView::HamtMap(copied_hamt)) =
            (source.view(), copied.view())
        else {
            panic!("explicit HAMT constructor must retain its representation")
        };
        assert!(source_hamt.ptr_eq(copied_hamt));
    }

    #[test]
    fn copy_into_preserves_multi_entry_flat_map_order_without_aliasing_children() {
        let source = Term::map_from_pairs(vec![
            (
                Term::tuple(vec![Term::int(3)]),
                Term::tuple(vec![Term::int(30)]),
            ),
            (
                Term::tuple(vec![Term::int(1)]),
                Term::tuple(vec![Term::int(10)]),
            ),
            (
                Term::tuple(vec![Term::int(2)]),
                Term::tuple(vec![Term::int(20)]),
            ),
        ]);
        let copied = source.copy_into(&mut crate::Arena::off_heap());
        let (ReprView::Map(source_map), ReprView::Map(copied_map)) = (source.view(), copied.view())
        else {
            panic!("three entries must retain the flat-map representation")
        };
        assert_eq!(source_map, copied_map);
        assert_eq!(
            copied_map
                .iter()
                .map(|(key, _)| key.as_tuple().unwrap()[0].as_int().unwrap())
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        for ((source_key, source_value), (copied_key, copied_value)) in
            source_map.iter().zip(copied_map.iter())
        {
            assert_ne!(source_key.raw_word(), copied_key.raw_word());
            assert_ne!(source_value.raw_word(), copied_value.raw_word());
        }
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn destination_copy_duplicates_shared_ordinary_dag_occurrences() {
        let shared = Term::tuple(vec![Term::int(7)]);
        let source = Term::tuple(vec![shared.clone(), shared]);
        let ReprView::Tuple(source_elements) = source.view() else {
            unreachable!()
        };
        assert_eq!(source_elements[0].raw_word(), source_elements[1].raw_word());

        let copied = source.copy_into(&mut crate::Arena::off_heap());
        let ReprView::Tuple(copied_elements) = copied.view() else {
            unreachable!()
        };
        assert_ne!(copied_elements[0].raw_word(), copied_elements[1].raw_word());
        assert_eq!(copied_elements[0], copied_elements[1]);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn consuming_one_shared_owner_leaves_box_and_cons_siblings_live() {
        let boxed = Term::tuple(vec![Term::tuple(vec![Term::int(1)])]);
        let boxed_sibling = boxed.clone();
        drop(boxed.into_repr_owned());
        assert_eq!(
            boxed_sibling.as_tuple().unwrap()[0].as_tuple().unwrap()[0].as_int(),
            Some(1)
        );

        let cons = Term::cons(Term::tuple(vec![Term::int(2)]), Term::nil());
        let cons_sibling = cons.clone();
        drop(cons.into_repr_owned());
        assert_eq!(
            cons_sibling.as_cons().unwrap().0.as_tuple().unwrap()[0].as_int(),
            Some(2)
        );
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn concurrent_consumption_keeps_atomic_box_and_cons_siblings_live() {
        use std::sync::Barrier;

        const ROUNDS: usize = 128;
        let drops = Arc::new(AtomicUsize::new(0));

        for round in 0..ROUNDS {
            let boxed_source = with_shared_boxes(|| {
                Term::tuple(vec![counted_resource(&drops), Term::int(round as i64)])
            });
            let boxed = crate::OffHeapTerm::detach(&boxed_source);
            drop(boxed_source);
            assert!(boxed_is_atomic(boxed.raw_word()));
            let boxed_sibling = boxed.clone();
            let barrier = Arc::new(Barrier::new(3));
            let threads = [boxed, boxed_sibling].map(|owner| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let crate::ReprOwned::Tuple(elements) = owner.into_term().into_repr_owned()
                    else {
                        panic!("atomic boxed owner changed shape")
                    };
                    assert!(elements[0].is_resource());
                    assert_eq!(elements[1].as_int(), Some(round as i64));
                })
            });
            barrier.wait();
            for thread in threads {
                thread.join().expect("atomic boxed consumer must survive");
            }
            assert_eq!(drops.load(Ordering::SeqCst), round * 2 + 1);

            let cons_source =
                with_shared_boxes(|| Term::cons(counted_resource(&drops), Term::int(round as i64)));
            let cons = crate::OffHeapTerm::detach(&cons_source);
            drop(cons_source);
            assert!(cons_is_shared(cons.raw_word()));
            let cons_sibling = cons.clone();
            let barrier = Arc::new(Barrier::new(3));
            let threads = [cons, cons_sibling].map(|owner| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let crate::ReprOwned::Cons(head, tail) = owner.into_term().into_repr_owned()
                    else {
                        panic!("atomic cons owner changed shape")
                    };
                    assert!(head.is_resource());
                    assert_eq!(tail.as_int(), Some(round as i64));
                })
            });
            barrier.wait();
            for thread in threads {
                thread.join().expect("atomic cons consumer must survive");
            }
            assert_eq!(drops.load(Ordering::SeqCst), (round + 1) * 2);
        }
    }

    #[test]
    fn drops_one_hundred_thousand_nested_unary_tuples_on_a_small_stack() {
        run_on_small_stack("deep-unary-tuple-drop", || {
            let mut term = Term::int(0);
            for _ in 0..DEEP_DROP_DEPTH {
                term = Term::tuple(vec![term]);
            }
            drop(term);
        });
    }

    #[test]
    fn drops_one_hundred_thousand_nested_list_heads_on_a_small_stack() {
        run_on_small_stack("deep-list-head-drop", || {
            let mut term = Term::int(0);
            for _ in 0..DEEP_DROP_DEPTH {
                term = Term::cons(term, Term::nil());
            }
            drop(term);
        });
    }

    #[test]
    fn boxed_head_proper_list_uses_a_bounded_inline_drop_frontier() {
        run_on_small_stack("boxed-head-list-drop", || {
            let mut list = Term::nil();
            for value in 0..DEEP_DROP_DEPTH {
                let head = Term::tuple(vec![Term::int(value as i64)]);
                list = Term::cons(head, list);
            }

            DROP_FRONTIER_MAX.with(|peak| peak.set(Some(0)));
            drop(list);
            let peak = DROP_FRONTIER_MAX.with(|peak| peak.replace(None).unwrap());

            // Every cons step retains its tail and processes its boxed head
            // first. The next spine cell is not dismantled until that head is
            // gone, so this 100k-cell list never spills the eight-term inline
            // worklist (and, more strongly, never retains more than two terms).
            assert_eq!(peak, 2);
        });
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn shared_cons_drop_ignores_an_arena_owned_child() {
        use crate::arena_kernel::Region;

        let mut region = Box::new(Region::new());
        let owner = crate::arena::ArenaOwner::new();
        // SAFETY: `region` outlives the guard and the arena-owned term built
        // while it is installed.
        let arena = unsafe {
            crate::arena::enter_current_arena((&raw mut *region) as *mut (), &owner, usize::MAX)
        };
        let arena_child = Term::cons(Term::int(1), Term::nil());
        assert!(!cons_is_shared(arena_child.raw_word()));
        assert_eq!(region.len(), 1);
        drop(arena);

        // Outside a process arena, this outer cell uses the shared Arc
        // fallback. Its final drop moves `arena_child` into the iterative drop
        // worklist; that unflagged child belongs to `region`, not to an Arc.
        let shared_outer = Term::cons(arena_child, Term::nil());
        assert!(cons_is_shared(shared_outer.raw_word()));
        drop(shared_outer);

        region.bulk_reclaim();
    }

    #[test]
    fn drops_deeply_mixed_boxed_payloads_on_a_small_stack() {
        run_on_small_stack("deep-mixed-boxed-drop", || {
            let drops = Arc::new(AtomicUsize::new(0));
            let term = deeply_mixed_boxed_term_from(counted_resource(&drops), DEEP_DROP_DEPTH);

            DROP_FRONTIER_MAX.with(|peak| peak.set(Some(0)));
            drop(term);
            let peak = DROP_FRONTIER_MAX.with(|peak| peak.replace(None).unwrap());

            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert!(peak <= 2, "unary mixed graph retained {peak} terms");
        });
    }

    #[test]
    fn thread_local_term_can_drop_after_worklist_initialization() {
        std::thread::spawn(|| {
            TLS_OWNED_TERM.with(|slot| {
                *slot.borrow_mut() = Some(deeply_mixed_boxed_term(1_000));
            });
            // Initialize and exercise the worklist after TLS_OWNED_TERM. A
            // destructible worklist TLS would be torn down first and make the
            // stored term's later destructor re-enter unavailable TLS state.
            drop(Term::tuple(vec![Term::tuple(vec![Term::int(1)])]));
        })
        .join()
        .expect("TLS-held term must drop cleanly during thread teardown");
    }

    #[test]
    fn panicking_resource_drop_restores_the_worklist() {
        let erased: Arc<dyn crate::ErasedResource> = Arc::new(PanickingDrop);
        let term = Term::resource(crate::ResourceRef::from_erased(
            erased,
            "test::PanickingDrop",
        ));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(term)));
        assert!(result.is_err());

        // A stale pointer would target the unwound frame. A fresh deep drop on
        // the same thread must install and drain its own worklist instead.
        drop(deeply_mixed_boxed_term(10_000));
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn final_rc_owner_drops_a_deep_graph_but_an_earlier_owner_does_not() {
        let drops = Arc::new(AtomicUsize::new(0));
        let term = deeply_mixed_boxed_term_from(counted_resource(&drops), 10_000);
        assert!(!boxed_is_atomic(term.raw_word()));
        let survivor = term.clone();
        assert_eq!(boxed_strong_count(term.raw_word()), 2);

        drop(term);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(survivor.is_map());
        assert_eq!(boxed_strong_count(survivor.raw_word()), 1);
        drop(survivor);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn final_arc_owner_drops_a_deep_graph_but_an_earlier_owner_does_not() {
        let drops = Arc::new(AtomicUsize::new(0));
        let term =
            with_shared_boxes(|| deeply_mixed_boxed_term_from(counted_resource(&drops), 10_000));
        assert!(boxed_is_atomic(term.raw_word()));
        let survivor = term.clone();
        assert_eq!(boxed_strong_count(term.raw_word()), 2);

        drop(term);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(survivor.is_map());
        assert_eq!(boxed_strong_count(survivor.raw_word()), 1);
        drop(survivor);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// `Boxed` is allocated (as `Arc<Boxed>` / `Box<Boxed>`) for EVERY boxed
    /// term -- atom, float, small tuple, map node, binary -- so its size is the
    /// per-term malloc cost (metered by `benches/term_alloc.rs`). Its size is
    /// the max over all variants, so a
    /// single fat COLD variant taxes every common term. `Fun` (128 B) and the
    /// magic-ref payload (~64 B) are boxed away to keep `Boxed` at the `Ref`
    /// floor (48 B including the enum discriminant). This guard fails loudly if a new
    /// or grown variant re-inflates it: box the giant, do not let `Boxed` creep.
    /// `Ref` (every monitor / spawn / `make_ref`) is the largest HOT variant and
    /// intentionally stays inline -- it sets the floor.
    #[test]
    fn boxed_stays_at_the_ref_floor_so_common_terms_alloc_cheap() {
        let size = std::mem::size_of::<Boxed>();
        assert_eq!(
            size, 48,
            "size_of::<Boxed>() = {size}, expected 48: a variant re-inflated the \
             per-term alloc. Box the new giant (cf. Fun / MagicRef) rather than \
             taxing every boxed term."
        );
    }

    /// The store-site off-heap checker walks a term and reports the first cell
    /// resident in a registered young `Region`. An off-heap (`Box`-RAII) term has
    /// none; once a range covering one of its cells is registered (as the
    /// scheduler does per-process under the leak-poison diagnostic), the walker
    /// finds it -- this is what fires the `debug_assert_off_heap` store guard.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn first_arena_resident_flags_a_registered_cell() {
        use crate::Term;
        // A `[1, 2]` list built outside any process slot -> off-heap Box cons.
        let list = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        // Off-heap, no registered ranges: the invariant holds.
        crate::arena::record_owner_ranges(99, &[]);
        assert!(
            list.first_arena_resident().is_none(),
            "an off-heap list must satisfy the store invariant"
        );
        // Register a range covering the head cons cell -> now it reads as a
        // collectable arena cell (simulating a process's young region owning it).
        let addr = cons_addr(list.raw_word());
        crate::arena::record_owner_ranges(99, &[(addr, addr + 16)]);
        assert_eq!(
            list.first_arena_resident(),
            Some(addr),
            "a cell inside a registered region must be flagged at the store site"
        );
        // Clear the range so the global registry does not leak into other tests.
        crate::arena::record_owner_ranges(99, &[]);
        assert!(list.first_arena_resident().is_none());
    }

    /// The boundary checker must be ARMED with no `DREAMVM_GC_LEAK_POISON` and an
    /// empty cross-process registry -- the state of a plain
    /// `cargo test --features unsafe-arena` run. With a real process `Region`
    /// installed as the current arena (exactly what the scheduler does at
    /// context-IN), a cons built in that arena reads as resident WITHOUT any
    /// `record_owner_ranges` call. This is the proof that the debug-build arming
    /// is a working guard, not a walk that always returns `None`.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[test]
    fn current_arena_arms_the_checker_without_the_registry() {
        use crate::Term;
        use crate::arena_kernel::Region;

        // Registry empty (no poison): the poison-gated path cannot flag anything.
        let mut region = Box::new(Region::new());
        let owner = crate::arena::ArenaOwner::new();
        // SAFETY: `region` outlives the guard and is reclaimed only after the
        // guard drops below.
        let arena = unsafe {
            crate::arena::enter_current_arena((&raw mut *region) as *mut (), &owner, usize::MAX)
        };

        // Built in-arena -> its cells live in `region`'s young slabs.
        let list = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        let resident = list.first_arena_resident();
        assert!(
            resident.is_some(),
            "an in-arena cons must read as resident via the current-arena arm, \
             with no registry populated"
        );

        // An off-heap copy must satisfy the invariant (this is what every store
        // site detaches to): `Arena::off_heap()` forces `copy_into`'s `Box`
        // fallback even with a process arena installed.
        let off = list.copy_into(&mut crate::Arena::off_heap());
        assert!(
            off.first_arena_resident().is_none(),
            "an off-heap detached copy must satisfy the store invariant"
        );
        // And the guard itself must accept it without panicking.
        off.debug_assert_off_heap("test off-heap copy");

        // Cleanup: clear the arena and reclaim before the region drops so the
        // global thread-local does not leak a dangling pointer into other tests.
        drop(arena);
        std::mem::forget(list);
        std::mem::forget(off);
        region.bulk_reclaim();
    }

    /// The same in-arena cell must make `debug_assert_off_heap` PANIC -- the
    /// tripwire firing on a forgotten detach, armed by `cfg!(debug_assertions)`
    /// alone (tests build with debug assertions on), no poison env.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[test]
    #[should_panic(expected = "off-heap store invariant violated")]
    fn debug_assert_off_heap_panics_on_an_in_arena_cell() {
        use crate::Term;
        use crate::arena_kernel::Region;

        let mut region = Box::new(Region::new());
        let owner = crate::arena::ArenaOwner::new();
        // SAFETY: the guard unwinds before `region`, clearing the thread-local
        // pointer even though the assertion below intentionally panics.
        let _arena = unsafe {
            crate::arena::enter_current_arena((&raw mut *region) as *mut (), &owner, usize::MAX)
        };
        let list = Term::cons(Term::int(1), Term::nil());
        // This is the forgotten-detach shape: storing an in-arena term without
        // copy_into(off_heap). The guard must panic here in a debug build.
        list.debug_assert_off_heap("forgotten detach repro");
        // Unreachable; the arena guard still clears the thread-local on unwind.
        std::mem::forget(list);
        region.bulk_reclaim();
    }

    #[test]
    fn small_int_round_trips_across_the_i61_boundary() {
        for n in [0i64, 1, -1, 42, -42, SMALL_MAX, SMALL_MIN] {
            let w = small_encode(n).expect("in i61 range");
            assert_eq!(w & TAG_MASK, TAG_SMALL);
            assert_eq!(small_decode(w), n, "round-trip for {n}");
            assert_eq!(classify(w), Tag::Small(n));
        }
    }

    #[test]
    fn out_of_range_small_must_box() {
        assert!(small_encode(SMALL_MAX + 1).is_none());
        assert!(small_encode(SMALL_MIN - 1).is_none());
        assert!(small_encode(i64::MAX).is_none());
        assert!(small_encode(i64::MIN).is_none());
    }

    #[test]
    fn special_words_classify() {
        assert_eq!(NIL_WORD, 6);
        assert_eq!(NON_VALUE_WORD, 14);
        assert_eq!(classify(NIL_WORD), Tag::Nil);
        assert_eq!(classify(NON_VALUE_WORD), Tag::NonValue);
    }

    #[test]
    fn boxed_word_round_trips_and_frees() {
        let w = boxed_alloc(Boxed::Float(1.5));
        assert_eq!(w & TAG_MASK, TAG_BOXED);
        assert_eq!(classify(w), Tag::Boxed);
        // SAFETY: `w` is a live boxed word; borrow then take exactly once.
        let borrowed = unsafe { boxed_ref(w) };
        assert!(matches!(borrowed, Boxed::Float(v) if *v == 1.5));
        let taken = unsafe { boxed_take(w) };
        assert!(matches!(taken, Boxed::Float(v) if v == 1.5));
    }

    #[test]
    fn cons_word_round_trips_and_frees() {
        let w = cons_alloc(Term::int(1), Term::nil());
        assert_eq!(w & TAG_MASK, TAG_CONS);
        assert_eq!(classify(w), Tag::Cons);
        // SAFETY: `w` is a live cons word; take exactly once.
        let (head, tail) = unsafe { cons_take(w) };
        assert_eq!(head.as_int(), Some(1));
        assert!(tail.is_nil());
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn out_of_slot_cons_releases_nested_storage_after_last_clone() {
        use std::any::Any;

        struct Probe;

        impl crate::ErasedResource for Probe {
            fn is_closed(&self) -> bool {
                false
            }

            fn force_close(&self) {}

            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let inner: std::sync::Arc<dyn crate::ErasedResource> = std::sync::Arc::new(Probe);
        let weak = std::sync::Arc::downgrade(&inner);
        let list = Term::cons(
            Term::resource(crate::ResourceRef::from_erased(inner, "test::Probe")),
            Term::nil(),
        );
        let sibling = list.clone();

        drop(list);
        assert!(weak.upgrade().is_some());
        drop(sibling);
        assert!(
            weak.upgrade().is_none(),
            "the out-of-slot Arc cons path must release its nested graph"
        );
    }

    /// `deep_copy_word` creates a fresh outer box and retains the binary's
    /// shared byte storage for every size.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn deep_copy_binary_shares_inner_bytes_in_a_fresh_outer_box() {
        // Exercise sizes below, at, and above OTP's 64-byte on-heap limit.
        for len in [8usize, 64, 65, 4096] {
            let src = Term::binary(vec![0xABu8; len]);
            let src_w = src.raw_word();
            assert_eq!(
                boxed_strong_count(src_w),
                1,
                "fresh box starts at 1 (len={len})"
            );
            let copy = Term::from_raw_word(deep_copy_word(src_w));
            assert_eq!(copy, src, "byte-equal copy (len={len})");
            assert_ne!(
                copy.raw_word(),
                src_w,
                "FRESH outer box, distinct word -- outer NOT aliased (len={len})"
            );
            assert_eq!(
                boxed_strong_count(src_w),
                1,
                "source's OUTER box strong-count unchanged: no outer alias (len={len})"
            );
            // Drop the source: the shared inner `Arc<[u8]>` keeps the bytes alive
            // (no premature free, no double-free).
            let expect = vec![0xABu8; len];
            drop(src);
            assert_eq!(
                copy.as_binary(),
                Some(&expect[..]),
                "shared inner bytes survive the source's drop (len={len})"
            );
        }
    }

    /// Large-map entries are detached when the HAMT is constructed, so a
    /// cross-boundary copy can retain the immutable HAMT nodes while giving the
    /// destination its own outer term box.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[cfg_attr(miri, ignore)]
    #[test]
    fn deep_copy_hamt_shares_detached_nodes_in_a_fresh_outer_box() {
        use crate::arena_kernel::Region;

        // Build one value in a process arena. Promotion to a HAMT must detach it
        // before the source region can be reclaimed.
        let mut source_region = Box::new(Region::new());
        let owner = crate::arena::ArenaOwner::new();
        // SAFETY: `source_region` outlives the guard and is reclaimed after it
        // drops.
        let arena = unsafe {
            crate::arena::enter_current_arena(
                (&raw mut *source_region) as *mut (),
                &owner,
                usize::MAX,
            )
        };
        let resident = Term::cons(Term::int(17), Term::nil());
        assert!(resident.first_arena_resident().is_some());
        let source = Term::map_from_pairs(
            (0..64)
                .map(|i| {
                    let value = if i == 17 {
                        resident.clone()
                    } else {
                        Term::int(i * 10)
                    };
                    (Term::int(i), value)
                })
                .collect(),
        );
        let crate::HamtIterationSnapshot::Building(mut snapshot_builder) = source
            .hamt_iteration_snapshot()
            .expect("promoted map has HAMT snapshot storage")
        else {
            panic!("fresh HAMT must have an empty iteration cache")
        };
        let snapshot = snapshot_builder
            .advance(64)
            .expect("all 64 detached entries fit in this test slice");
        assert_eq!(snapshot.len(), 64);
        drop(arena);
        std::mem::forget(resident);
        source_region.bulk_reclaim();
        assert!(
            source.first_arena_resident().is_none(),
            "promoted HAMT entries must not retain the reclaimed source arena"
        );

        let source_word = source.raw_word();
        let copy = source.copy_into(&mut crate::Arena::off_heap());
        assert_eq!(copy, source);
        assert_ne!(
            copy.raw_word(),
            source_word,
            "the destination must own a fresh outer map box"
        );
        let (ReprView::HamtMap(source_hamt), ReprView::HamtMap(copy_hamt)) =
            (source.view(), copy.view())
        else {
            panic!("64 entries must use the HAMT representation")
        };
        assert!(
            source_hamt.ptr_eq(copy_hamt),
            "copy_into should structurally share detached HAMT nodes"
        );
        let crate::HamtIterationSnapshot::Ready(copy_snapshot) = copy
            .hamt_iteration_snapshot()
            .expect("copied HAMT retains snapshot storage")
        else {
            panic!("copy_into must share the already-published snapshot")
        };
        assert!(
            std::sync::Arc::ptr_eq(&snapshot, &copy_snapshot),
            "unchanged cross-arena copies share the detached snapshot"
        );

        // Releasing the source outer box and its HAMT handle must leave the
        // shared destination graph live and independent.
        drop(source);
        copy.debug_assert_off_heap("copied HAMT");
        let ReprView::HamtMap(copy_hamt) = copy.view() else {
            panic!("copy changed representation")
        };
        let value = copy_hamt.get(&Term::int(17)).expect("copied key 17");
        let (head, tail) = value.as_cons().expect("copied list value");
        assert_eq!(head.as_int(), Some(17));
        assert!(tail.is_nil());
        let cached_value = copy_snapshot
            .iter()
            .find_map(|(key, value)| (key.as_int() == Some(17)).then_some(value))
            .expect("cached key 17");
        let (head, tail) = cached_value
            .as_cons()
            .expect("cached detached list value survives source reclaim");
        assert_eq!(head.as_int(), Some(17));
        assert!(tail.is_nil());
    }

    /// GAP-9 regression: the boxed-`Arc` over-release in the spawn-arg copy path.
    ///
    /// The triggering shape is `spawn`/`spawn_monitor` of a fun whose captured
    /// environment (the child's argument list) contains a boxed `Boxed::Fun` in a
    /// LIST -- e.g. an arg `[Fun]`. `set_args` used to `clone()` each arg into the
    /// child's registers. Under the C4 copying collector cons `Clone` is a
    /// verbatim WORD COPY (section 9.3.3): cloning `[Fun]` produces a word
    /// ALIASING the same cons cell and does NOT bump the head `Boxed::Fun`'s
    /// `Arc` strong count. The source's off-heap spine and the child's rootset
    /// then share ONE `Arc` count for the fun; whichever drops it first frees the
    /// box while the other still references it -> the next GC scan of the
    /// survivor's cons reaches the freed fun via `visit_boxed_interior_slots` ->
    /// `boxed_mut` (the `0x0`/null-deref abort). The fix routes spawn args
    /// through `copy_into` (deep copy), giving the child an INDEPENDENT graph.
    ///
    /// This test pins the refcount contract directly: cloning a list-with-a-fun
    /// is a share that does NOT bump the fun (the bug's enabling condition),
    /// while `copy_into` produces a fresh, independently-counted fun that
    /// survives the source's drop -- the word-ownership invariant restored.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn copy_into_independently_counts_a_fun_inside_a_list_gap9() {
        use crate::{AtomIndex, FunKind};

        fn an_atom_index(s: &str) -> AtomIndex {
            AtomIndex::pack(s.parse().expect("valid atom string"), 0, 0)
        }

        fn a_fun() -> Term {
            Term::fun(FunClosure {
                module: an_atom_index("gap9_mod"),
                function: an_atom_index("gap9_fun"),
                arity: 0,
                fun_label: 0,
                env: vec![],
                index: 0,
                old_index: 0,
                old_uniq: 0,
                new_uniq: None,
                kind: FunKind::Local,
                creator: None,
            })
        }

        // The "spawn arg": a one-element list holding a boxed fun, exactly the
        // shape `closure.env.clone()` produces when a fun captures another fun in
        // a list. A fresh fun box starts at strong count 1.
        let list = Term::cons(a_fun(), Term::nil());
        let fun_word = list.as_cons().expect("cons").0.raw_word();
        assert_eq!(fun_word & TAG_MASK, TAG_BOXED, "head is a boxed fun");
        assert_eq!(boxed_strong_count(fun_word), 1, "fresh fun box starts at 1");

        // The OLD `set_args` path -- `clone()` -- is a verbatim cons word copy
        // that does NOT bump the head fun's Arc. Both the source list and the
        // clone now reference the SAME fun box at strong count 1: the over-share
        // that GAP-9 turned into a use-after-free.
        let aliased = list.clone();
        assert_eq!(
            boxed_strong_count(fun_word),
            1,
            "cloning a list-with-a-fun ALIASES the fun without bumping its Arc \
             (the GAP-9 enabling condition)"
        );
        drop(aliased);

        // The FIXED `set_args` path -- `copy_into` -- deep-copies the spine and
        // `deep_copy_word`s the head fun into its OWN allocation. The source's
        // fun is untouched (still a fresh, independent box); the copy holds a
        // separate fun the destination solely owns.
        let copied = list.copy_into(&mut crate::Arena::off_heap());
        let copied_fun_word = copied.as_cons().expect("cons").0.raw_word();
        assert_ne!(
            copied_fun_word, fun_word,
            "copy_into gives the destination an INDEPENDENT fun box, not an alias"
        );
        assert_eq!(
            boxed_strong_count(fun_word),
            1,
            "the source fun is unshared after copy_into"
        );
        assert_eq!(
            boxed_strong_count(copied_fun_word),
            1,
            "the copied fun is unshared (its own allocation)"
        );

        // Dropping the source must NOT free the copy's fun: the independent
        // counts mean no premature free, no double-free -- the invariant the
        // UAF violated.
        drop(list);
        assert_eq!(
            boxed_strong_count(copied_fun_word),
            1,
            "the copied fun survives the source's drop intact (no UAF)"
        );
        assert!(
            matches!(copied.as_cons().expect("cons").0.view(), ReprView::Fun(_)),
            "the copied fun is still a live, readable closure after the source drops"
        );
    }
}
