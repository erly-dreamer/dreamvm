#![forbid(unsafe_code)]

//! Rustler `0.37.4` compatibility core: the `Env`/`NifTerm` encoder and decoder
//! types, `OwnedEnv` (`DetachedArena`), and the `invoke_rustler_nif` adapters
//! running directly over `BifCtx<'call>`, `ColdResourceTable`, and
//! `OriginAlloc<Binary>` / `OriginAlloc<Processes>`.
//!
//! Encoding never stages through `TermDocument` / `OwnedTerm`; terms are built
//! straight into the call's heap. Byte payloads are shared where backing storage
//! is shared (`RefcBin`/`SubBin` views borrow through a cloned `Arc`) and copied
//! where it is not (`HeapBin` pins, byte-multiple unaligned views, and the first
//! freeze of a writable backing).

use core::any::Any;
use core::cell::{Cell, OnceCell, RefCell};
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use std::alloc::{Allocator, Global};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::mem::DropGuard;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock};

use dreamvm_core_heap::bigint::{
    from_i64, from_i128, from_u64, from_u128, to_i64_in_heap, to_i128_in_heap,
};
use dreamvm_core_heap::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, binary_resource_in_heap, extract_otp_bitstring_raw,
    sub_bitstring_slice_raw, unwrap_bit_window_in_heap,
};
use dreamvm_core_heap::cold_resources::{
    ColdCustodyTable, ColdHandleId, ColdKind, ColdRef, ColdResourceTable, ResourceArc,
    ResourceDtor, SharedColdResourceTable, alloc_cold_handle_in_heap,
    alloc_untracked_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::compare::{beam_cmp_in_heap, beam_eq_arith_in_heap, beam_eq_exact_in_heap};
use dreamvm_core_heap::etf_wire::{
    RawWordSource, collect_map_pairs_iter, local_ref_wire_numbers, read_bitstring,
};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_pairs_raw,
    alloc_flatmap_pairs_with_atoms_raw, alloc_flatmap_sharing_keys,
    alloc_flatmap_with_descriptor_raw, flatmap_keys_word,
};
use dreamvm_core_heap::hamt::{alloc_hamt_from_pairs, dream_map_hash64, map_put_raw};
use dreamvm_core_heap::literal_pool::LiteralSnapshot;
use dreamvm_core_heap::origin_alloc::{Binary, OriginAlloc};
use dreamvm_core_heap::region::{
    BinBacking, DEFAULT_BIN_VHEAP_LIMIT, HeapCheckpoint, HeapErr, HeapMut, OffHeapBinTable,
    OverflowScratch, ProcWordVec, RegionOwner, TrackedBinBox, TurnRead, alloc_tracked_bin_box,
    compute_flatmap_flags, decode_header_layout, for_each_cold_carrier,
};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable,
    BOOTSTRAP_ATOMS, BrandWord, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_HAS_MOD_ID,
    CLOSURE_FLAG_NATIVE_FUN, CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE,
    HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_MATCH_CTX, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_EMPTY_TUPLE_TAG, IMM_NIL_TAG, IMM_PID_TAG,
    IMM_PORT_TAG, RawWord, SPACE_DETACHED, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
};
use erly_symbols::term_hash::{
    BigInteger, BitString as HashBitString, HashError, RecordField, RecordValueOrder, TermSource,
    TermView, make_hash2,
};

use crate::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal};

/// Hard `system_limit` cap (`256 MiB`) on `OwnedNifBinary` / `NewBinary` allocations.
pub const MAX_NIF_BINARY_BYTES: usize = 256 * 1024 * 1024;

/// Hard `system_limit` cap on container decoders before calling `with_capacity`.
pub const MAX_NIF_CONTAINER_LEN: usize = 16 * 1024 * 1024;

const SMALL_PIN_PAGE_SLOTS: usize = 64;
const REFC_PIN_PAGE_SLOTS: usize = 16;

static PROBE_BOOTSTRAP_ATOMS: LazyLock<AtomTable> = LazyLock::new(AtomTable::with_bootstrap);

/// Returns `true` iff `w` is an immediate word (`TAG_SMALL` `0b000` or `TAG_IMM` `0b001`).
/// Unlike `!w.is_direct_ptr()`, this correctly returns `false` for `TAG_OVERFLOW` (`0b111`).
#[inline(always)]
pub const fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & 0b110) == 0
}

#[inline(always)]
const fn is_cons_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_CONS || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
}

#[inline(always)]
const fn is_tuple_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_TUPLE || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_TUPLE)
}

const TAG_IMM_BITS: u64 = 0b001;

// ============================================================================
// Rustler `0.37.4` TermType, Errors, Options, & Truthiness
// ============================================================================

/// Rustler `0.37.4` term classification with explicit `Bitstring` and `EmptyList` distinction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TermType {
    Atom,
    Binary,
    Bitstring,
    Float,
    Fun,
    Integer,
    List,
    Map,
    Pid,
    Port,
    Ref,
    Tuple,
    EmptyList,
    Unknown,
}

/// Rustler `0.37.4` NIF error signaling return vs raise semantics.
pub enum NifError {
    BadArg,
    Atom(&'static str),
    RaiseAtom(&'static str),
    RaiseTerm(Box<dyn Encoder>),
    Term(Box<dyn Encoder>),
}

impl fmt::Debug for NifError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadArg => write!(f, "NifError::BadArg"),
            Self::Atom(name) => write!(f, "NifError::Atom({name})"),
            Self::RaiseAtom(name) => write!(f, "NifError::RaiseAtom({name})"),
            Self::RaiseTerm(_) => write!(f, "NifError::RaiseTerm(<term>)"),
            Self::Term(_) => write!(f, "NifError::Term(<term>)"),
        }
    }
}

pub type Error = NifError;
pub type NifResult<T> = Result<T, NifError>;

/// Erlang-style option encoding `None` as `undefined`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErlOption<T>(pub Option<T>);

impl<T> ErlOption<T> {
    #[inline(always)]
    pub const fn some(value: T) -> Self {
        Self(Some(value))
    }

    #[inline(always)]
    pub const fn none() -> Self {
        Self(None)
    }
}

impl<T> Default for ErlOption<T> {
    #[inline(always)]
    fn default() -> Self {
        Self(None)
    }
}

impl<T> From<Option<T>> for ErlOption<T> {
    #[inline(always)]
    fn from(value: Option<T>) -> Self {
        Self(value)
    }
}

impl<T> From<ErlOption<T>> for Option<T> {
    #[inline(always)]
    fn from(value: ErlOption<T>) -> Self {
        value.0
    }
}

/// Elixir truthiness wrapper: only `false` and `nil` decode as `false`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Truthy(pub bool);

// ============================================================================
// `#![forbid(unsafe_code)]` Call-Scoped Pinning Arena (`OriginAlloc<Binary>`)
// ============================================================================

type KeptHandleMap = HashMap<(u32, u32), Arc<dyn Any + Send + Sync>>;

const PIN_ARENA_MAX_PAGES: usize = 28;

type PinPageSlots<T> = Box<[OnceCell<T>], OriginAlloc<Binary>>;
type PinPageDir<T> = Box<[OnceCell<PinPageSlots<T>>; PIN_ARENA_MAX_PAGES], OriginAlloc<Binary>>;

struct PinPages<T> {
    dir: OnceCell<PinPageDir<T>>,
    count: Cell<usize>,
}

impl<T> PinPages<T> {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            dir: OnceCell::new(),
            count: Cell::new(0),
        }
    }

    #[inline]
    fn next_slot(&self, first_slots: usize) -> Option<&OnceCell<T>> {
        let idx = self.count.get();
        self.count.set(idx + 1);
        let page_idx = (idx / first_slots + 1).ilog2() as usize;
        let dir = self.dir.get_or_init(|| {
            Box::new_in(
                [const { OnceCell::new() }; PIN_ARENA_MAX_PAGES],
                OriginAlloc::new(),
            )
        });
        let page_cell = dir.get(page_idx)?;
        let page = page_cell.get_or_init(|| {
            let slots = first_slots << page_idx;
            let mut vec = Vec::with_capacity_in(slots, OriginAlloc::new());
            vec.resize_with(slots, OnceCell::new);
            vec.into_boxed_slice()
        });
        page.get(idx - first_slots * ((1usize << page_idx) - 1))
    }
}

enum PinnedRefc {
    Arc(Arc<TrackedBinBox>),
    Owned(Box<[u8], OriginAlloc<Binary>>),
}

impl PinnedRefc {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Arc(a) => a.as_ref().as_ref(),
            Self::Owned(b) => b.as_ref(),
        }
    }
}

struct CallPinArena {
    small: PinPages<[u8; ON_HEAP_BIN_LIMIT]>,
    refc: PinPages<PinnedRefc>,
    pinned_bytes: Cell<usize>,
}

impl CallPinArena {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            small: PinPages::new(),
            refc: PinPages::new(),
            pinned_bytes: Cell::new(0),
        }
    }

    fn pin_small<'a>(&'a self, bytes: &[u8]) -> &'a [u8] {
        if bytes.is_empty() {
            return &[];
        }
        let len = bytes.len().min(ON_HEAP_BIN_LIMIT);
        let mut arr = [0u8; ON_HEAP_BIN_LIMIT];
        if let (Some(dst), Some(src)) = (arr.get_mut(..len), bytes.get(..len)) {
            dst.copy_from_slice(src);
        }
        self.pinned_bytes.set(self.pinned_bytes.get() + len);
        let Some(slot) = self.small.next_slot(SMALL_PIN_PAGE_SLOTS) else {
            return &[];
        };
        let stored = slot.get_or_init(|| arr);
        stored.get(..len).unwrap_or(&[])
    }

    fn pin_refc(&self, entry: PinnedRefc) -> &[u8] {
        let len = entry.as_slice().len();
        self.pinned_bytes.set(self.pinned_bytes.get() + len);
        let Some(slot) = self.refc.next_slot(REFC_PIN_PAGE_SLOTS) else {
            return &[];
        };
        let stored = slot.get_or_init(|| entry);
        stored.as_slice()
    }
}

// ============================================================================
// Resource Table Borrowing, `NifCallState<'a>`, & `8 B Copy` `Env<'a>`
// ============================================================================

/// Borrowed or shared `ColdResourceTable` handle visible inside an `Env<'a>`.
pub enum ResourceTableRef<'a> {
    None,
    Borrowed(&'a ColdResourceTable),
    BorrowedMut(&'a mut ColdResourceTable),
    Shared(&'a SharedColdResourceTable),
}

impl<'a> ResourceTableRef<'a> {
    fn get_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<ResourceArc<T>> {
        match self {
            Self::None => None,
            Self::Borrowed(tbl) => tbl.get_resource_arc::<T>(slot_idx, generation),
            Self::BorrowedMut(tbl) => tbl.get_resource_arc::<T>(slot_idx, generation),
            Self::Shared(tbl) => tbl.get_resource_arc::<T>(slot_idx, generation),
        }
    }

    fn alloc_resource_arc<T: Any + Send + Sync + 'static>(
        &mut self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
    ) -> Option<(ColdHandleId, ResourceArc<T>)> {
        match self {
            Self::BorrowedMut(tbl) => Some(tbl.alloc_resource_arc(arc, dtor)),
            Self::Shared(tbl) => {
                let (cold, holder) = tbl.alloc_resource_arc(arc, dtor);
                Some((cold.id(), holder))
            }
            Self::None | Self::Borrowed(_) => None,
        }
    }
}

/// Mutable call state backing `Env<'a>` across both `BifCtx<'call>` and `OwnedEnv` (`DetachedArena`).
pub struct NifCallState<'a> {
    pub heap: HeapMut<'a>,
    pub atoms: &'a AtomTable,
    pub resources: ResourceTableRef<'a>,
    pub self_pid: Option<RawWord>,
    pub badarg_marked: bool,
    owned_arena: Option<(u64, u64)>,
    kept_handles: Option<KeptHandleMap>,
    _brand: PhantomData<fn(&'a ()) -> &'a ()>,
}

impl<'a> NifCallState<'a> {
    fn retain_resource_arc<T: Any + Send + Sync + 'static>(
        &mut self,
        id: ColdHandleId,
        arc: &ResourceArc<T>,
    ) {
        self.kept_handles
            .get_or_insert_with(HashMap::new)
            .entry((id.slot_idx, id.generation))
            .or_insert_with(|| Arc::new(arc.clone()));
    }

    fn lookup_kept_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        id: ColdHandleId,
    ) -> Option<ResourceArc<T>> {
        self.kept_handles
            .as_ref()?
            .get(&(id.slot_idx, id.generation))
            .and_then(|any_arc| any_arc.downcast_ref::<ResourceArc<T>>())
            .cloned()
    }
}

/// Stack-allocated frame backing `Env<'a>` (`8 B` `Copy`) with zero heap allocations on fast paths.
pub struct NifEnvFrame<'a> {
    state: RefCell<NifCallState<'a>>,
    pins: CallPinArena,
}

/// Zero-`dyn` `8 B` `Copy` Rustler call environment referencing `&'a NifEnvFrame<'a>`.
#[derive(Clone, Copy)]
pub struct Env<'a>(&'a NifEnvFrame<'a>);

const _: () = assert!(core::mem::size_of::<Env<'static>>() == 8);

impl<'a> Env<'a> {
    /// A binary term sharing `shared`'s bytes zero-copy, whatever their size, as a
    /// resource binary must (`enif_make_resource_binary`).
    pub fn shared_binary(&self, shared: Arc<TrackedBinBox>) -> NifTerm<'a> {
        let len = shared.len();
        let charge = shared.vheap_bytes();
        let mut st = self.0.state.borrow_mut();
        let bin_id = st.heap.bins.alloc_shared_arc(shared);
        st.heap.note_refc_bin_young(charge);
        let raw = st.heap.heap_alloc_refc_header(len, bin_id);
        NifTerm { env: *self, raw }
    }

    #[inline(always)]
    pub fn pid(&self) -> Option<NifTerm<'a>> {
        let raw = self.0.state.borrow().self_pid?;
        Some(NifTerm { env: *self, raw })
    }

    #[inline]
    pub fn make_ref(&self) -> NifTerm<'a> {
        let id = dreamvm_core_word::alloc_ref_id();
        let raw = self.0.state.borrow_mut().heap.alloc_local_ref(id);
        NifTerm { env: *self, raw }
    }

    #[inline]
    pub fn intern_atom(&self, name: &str) -> NifResult<NifAtom> {
        if name.chars().count() > 255 {
            return Err(NifError::BadArg);
        }
        // A full atom table raises `system_limit` in the calling process; OTP's
        // `enif_make_atom` would stop the emulator (see `AtomTableFull`).
        let st = self.0.state.borrow();
        let id = st
            .atoms
            .try_intern(name)
            .map_err(|_| NifError::RaiseAtom("system_limit"))?;
        Ok(NifAtom::for_table(id, st.atoms.table_id()))
    }

    #[inline]
    pub fn intern_atom_latin1(&self, bytes: &[u8]) -> NifResult<NifAtom> {
        if bytes.len() > 255 {
            return Err(NifError::BadArg);
        }
        let mut s = String::with_capacity(bytes.len());
        for &b in bytes {
            s.push(b as char);
        }
        let st = self.0.state.borrow();
        let id = st
            .atoms
            .try_intern(&s)
            .map_err(|_| NifError::RaiseAtom("system_limit"))?;
        Ok(NifAtom::for_table(id, st.atoms.table_id()))
    }

    #[inline]
    pub fn existing_atom(&self, name: &str) -> Option<NifAtom> {
        if name.chars().count() > 255 {
            return None;
        }
        let st = self.0.state.borrow();
        st.atoms
            .lookup(name)
            .map(|id| NifAtom::for_table(id, st.atoms.table_id()))
    }

    #[inline(always)]
    pub fn make_badarg_term(&self) -> NifTerm<'a> {
        self.0.state.borrow_mut().badarg_marked = true;
        NifTerm {
            env: *self,
            raw: RawWord::NON_VALUE,
        }
    }

    #[inline(always)]
    pub fn is_badarg_marked(&self) -> bool {
        self.0.state.borrow().badarg_marked
    }

    #[inline]
    pub fn error_tuple<E: Encoder>(&self, reason: E) -> NifTerm<'a> {
        let r = reason.encode(*self);
        let raw = self
            .0
            .state
            .borrow_mut()
            .heap
            .alloc_tuple2(RawWord::atom(ATOM_ERROR), r.raw);
        NifTerm { env: *self, raw }
    }

    #[inline]
    pub fn ok_tuple<T: Encoder>(&self, value: T) -> NifTerm<'a> {
        let v = value.encode(*self);
        let raw = self
            .0
            .state
            .borrow_mut()
            .heap
            .alloc_tuple2(RawWord::atom(ATOM_OK), v.raw);
        NifTerm { env: *self, raw }
    }

    /// Cumulative bytes this call's pin arena has charged so far. Every pin adds
    /// its full stored slice length, so inspecting the same backing repeatedly
    /// (for example each subview taken over a cloned refc `Arc`) charges it
    /// again: this counts pinned extents, not distinct retained backing.
    #[inline]
    pub fn pinned_bytes(&self) -> usize {
        self.0.pins.pinned_bytes.get()
    }

    pub fn alloc_resource<T: Any + Send + Sync + 'static>(
        &self,
        value: T,
    ) -> NifResult<ResourceArc<T>> {
        let mut st = self.0.state.borrow_mut();
        let (id, arc) = st
            .resources
            .alloc_resource_arc(Arc::new(value), None)
            .ok_or(NifError::BadArg)?;
        st.retain_resource_arc(id, &arc);
        Ok(arc)
    }

    pub fn alloc_resource_with_dtor<T: Any + Send + Sync + 'static>(
        &self,
        value: T,
        dtor: impl FnOnce(&dyn Any) + Send + 'static,
    ) -> NifResult<ResourceArc<T>> {
        let mut st = self.0.state.borrow_mut();
        let (id, arc) = st
            .resources
            .alloc_resource_arc(Arc::new(value), Some(Box::new(dtor)))
            .ok_or(NifError::BadArg)?;
        st.retain_resource_arc(id, &arc);
        Ok(arc)
    }

    /// Saves `term` when this `Env<'a>` belongs to an `OwnedEnv` (`DetachedArena`).
    pub fn save(&self, term: NifTerm<'a>) -> NifResult<SavedTerm> {
        if !core::ptr::eq(self.0, term.env.0) {
            return Err(NifError::BadArg);
        }
        let st = self.0.state.borrow();
        let Some((arena_id, generation)) = st.owned_arena else {
            return Err(NifError::BadArg);
        };
        let root = term.raw;
        Ok(SavedTerm {
            root,
            arena_id,
            generation,
        })
    }

    /// Loads a `SavedTerm` belonging to this `OwnedEnv` (`DetachedArena`).
    pub fn load(&self, saved: &SavedTerm) -> NifResult<NifTerm<'a>> {
        let st = self.0.state.borrow();
        if st.owned_arena != Some((saved.arena_id, saved.generation)) {
            return Err(NifError::BadArg);
        }
        Ok(NifTerm {
            env: *self,
            raw: saved.root,
        })
    }

    /// Brands `raw` as a term of this frame. Pointer-bearing words must
    /// already belong to this environment's heap; a word minted against
    /// another frame's heap resolves against the wrong storage. Immediates
    /// carry no pointer, but identity words such as atoms carry dynamic ids
    /// that must still be valid in this VM.
    #[inline(always)]
    pub fn brand_raw(&self, raw: RawWord) -> NifTerm<'a> {
        NifTerm { env: *self, raw }
    }

    /// Allocates an external function term `fun module:fun/arity` using checked atom admission.
    pub fn alloc_ext_fun(&self, module: &str, fun: &str, arity: i64) -> NifResult<NifTerm<'a>> {
        if module.chars().count() > 255 || fun.chars().count() > 255 || !(0..=255).contains(&arity)
        {
            return Err(NifError::BadArg);
        }
        let mod_id = self.intern_atom(module)?.as_u32() as u64;
        let fun_id = self.intern_atom(fun)?.as_u32() as u64;
        let packed = (mod_id << 32) | fun_id;
        let raw = self.0.state.borrow_mut().heap.alloc_closure(
            CLOSURE_FLAG_EXT_FUN,
            packed,
            &[RawWord::small(arity)],
        );
        Ok(NifTerm { env: *self, raw })
    }

    pub fn alloc_sub_bitstring(
        &self,
        bin: NifTerm<'a>,
        bit_offset: usize,
        bit_len: usize,
    ) -> NifResult<NifTerm<'a>> {
        let mut st = self.0.state.borrow_mut();
        let raw = sub_bitstring_slice_raw(&mut st.heap, bin.raw, bit_offset, bit_len)
            .map_err(NifError::from_heap_err)?;
        Ok(NifTerm { env: *self, raw })
    }
}

/// Opens an `Env<'env>` over an active `BifCtx<'call>`.
///
/// The frame reborrows the context's heap fields and transfers its pending
/// overflow / old-write / literal-upgrade scratch into the NIF call state; a
/// drop guard copies the (possibly advanced) cursors and any pending scratch
/// back into the context. Opening the frame itself allocates nothing; the
/// callback allocates through the same young slice, and bytes it pins live in
/// the frame's call pin arena for the duration of the call.
pub fn with_nif_env<'call, R>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    self_pid: Option<RawWord>,
    f: impl for<'env> FnOnce(Env<'env>) -> R,
) -> R {
    let young_top_slot = &mut ctx.heap.young_top;
    let bin_vheap_slot = &mut ctx.heap.bin_vheap_young;
    let needs_gc_slot = &mut ctx.heap.needs_gc;
    let overflow_slot = &mut ctx.heap.overflow;
    let old_writes_slot = &mut ctx.heap.old_writes;
    let lit_upgrade_slot = &mut ctx.heap.lit_upgrade;
    let reborrowed = HeapMut {
        young: ctx.heap.young,
        young_top: *young_top_slot,
        old: ctx.heap.old,
        lit: ctx.heap.lit,
        bins: ctx.heap.bins,
        cold: ctx.heap.cold,
        bin_vheap_young: *bin_vheap_slot,
        bin_vheap_limit: ctx.heap.bin_vheap_limit,
        needs_gc: *needs_gc_slot,
        overflow: overflow_slot.take(),
        old_writes: old_writes_slot.take(),
        lit_upgrade: lit_upgrade_slot.take(),
    };
    let frame = NifEnvFrame {
        state: RefCell::new(NifCallState {
            heap: reborrowed,
            atoms,
            resources,
            self_pid,
            badarg_marked: false,
            owned_arena: None,
            kept_handles: None,
            _brand: PhantomData,
        }),
        pins: CallPinArena::new(),
    };
    let guard = DropGuard::new(
        (
            young_top_slot,
            bin_vheap_slot,
            needs_gc_slot,
            overflow_slot,
            old_writes_slot,
            lit_upgrade_slot,
            &frame,
        ),
        |(yt, bv, ng, ov, ow, lu, frame_ref)| {
            let mut st = frame_ref.state.borrow_mut();
            *yt = st.heap.young_top;
            *bv = st.heap.bin_vheap_young;
            *ng = st.heap.needs_gc;
            *ov = st.heap.overflow.take();
            *ow = st.heap.old_writes.take();
            *lu = st.heap.lit_upgrade.take();
        },
    );
    let out = f(Env(&frame));
    drop(guard);
    out
}

/// Convenience extension opening a NIF environment directly from a `RegionOwner`.
///
/// Returns `None` when the owner's watermarks are inconsistent with their
/// storage (the [`crate::RegionOwnerBifExt::with_bif_ctx`] contract);
/// otherwise the callback's result plus any [`OverflowScratch`] the callback
/// spilled into, which the caller owns (typically handed to a subsequent
/// collection).
pub trait RegionOwnerNifExt {
    /// Opens the NIF environment; see the trait docs for the `None` case and
    /// overflow ownership.
    fn with_nif_env<R>(
        &mut self,
        atoms: &AtomTable,
        resources: ResourceTableRef<'_>,
        self_pid: Option<RawWord>,
        f: impl for<'env> FnOnce(Env<'env>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)>;
}

impl RegionOwnerNifExt for RegionOwner {
    fn with_nif_env<R>(
        &mut self,
        atoms: &AtomTable,
        resources: ResourceTableRef<'_>,
        self_pid: Option<RawWord>,
        f: impl for<'env> FnOnce(Env<'env>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)> {
        use crate::RegionOwnerBifExt;
        self.with_bif_ctx(|ctx| with_nif_env(ctx, atoms, resources, self_pid, f))
    }
}

// ============================================================================
// `16 B Copy` `NifTerm<'a>`
// ============================================================================

/// `16 B` `Copy` Rustler term handle directly wrapping `(Env<'a>, RawWord)`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NifTerm<'a> {
    env: Env<'a>,
    raw: RawWord,
}

const _: () = assert!(core::mem::size_of::<NifTerm<'static>>() == 16);

impl fmt::Debug for NifTerm<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NifTerm({:?}, 0x{:016x})", self.get_type(), self.raw.0)
    }
}

impl PartialEq for NifTerm<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.eq_exact(*other)
    }
}

impl Eq for NifTerm<'_> {}

impl PartialOrd for NifTerm<'_> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NifTerm<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_exact(*other)
    }
}

impl Hash for NifTerm<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.hash_internal(0));
    }
}

impl<'a> NifTerm<'a> {
    #[inline(always)]
    pub const fn get_env(self) -> Env<'a> {
        self.env
    }

    #[inline(always)]
    pub const fn raw(self) -> RawWord {
        self.raw
    }

    /// Encodes a value into `env` as a `NifTerm<'a>`.
    #[inline]
    pub fn encode<T: Encoder>(env: Env<'a>, value: T) -> Self {
        value.encode(env)
    }

    /// Rebrands this term handle to `dst` in `O(1)` (`1` pointer comparison, panics on mismatch).
    #[inline]
    pub fn in_env<'to>(self, dst: Env<'to>) -> NifTerm<'to> {
        assert!(
            core::ptr::eq(
                self.env.0 as *const NifEnvFrame<'_> as *const (),
                dst.0 as *const NifEnvFrame<'_> as *const ()
            ),
            "NifTerm::in_env requires the term's own Env"
        );
        NifTerm {
            env: dst,
            raw: self.raw,
        }
    }

    #[inline]
    pub fn decode<T: Decoder<'a>>(self) -> NifResult<T> {
        T::decode(self)
    }

    /// Classifies this term per Rustler `0.37.4` (`Binary` vs `Bitstring` vs `EmptyList`).
    pub fn get_type(self) -> TermType {
        let w = self.raw.0;
        let tag = w & TAG_MASK;
        if tag == TAG_SMALL {
            return TermType::Integer;
        }
        if tag == TAG_IMM_BITS {
            return match w & IMM_BYTE_MASK {
                IMM_NIL_TAG => TermType::EmptyList,
                IMM_EMPTY_TUPLE_TAG => TermType::Tuple,
                IMM_ATOM_TAG => TermType::Atom,
                IMM_PID_TAG => TermType::Pid,
                IMM_PORT_TAG => TermType::Port,
                _ => TermType::Unknown,
            };
        }
        if is_cons_word(self.raw) {
            return TermType::List;
        }
        if is_tuple_word(self.raw) {
            return TermType::Tuple;
        }
        let st = self.env.0.state.borrow();
        let Some(tail) = st.heap.object_tail(self.raw, TAG_BOXED) else {
            return TermType::Unknown;
        };
        let Some(&hdr_w) = tail.first() else {
            return TermType::Unknown;
        };
        let hdr = hdr_w.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_BIG_INT => TermType::Integer,
            HDR_FLOAT => TermType::Float,
            HDR_FLATMAP | HDR_HAMT_NODE => TermType::Map,
            HDR_HEAP_BIN | HDR_REFC_BIN => TermType::Binary,
            HDR_SUB_BIN => {
                let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem == 0 {
                    TermType::Binary
                } else {
                    TermType::Bitstring
                }
            }
            HDR_CLOSURE => TermType::Fun,
            HDR_LOCAL_REF | HDR_COLD_HANDLE => TermType::Ref,
            HDR_EXTERNAL_ID => match (hdr >> 7) & 0b11 {
                0 => TermType::Pid,
                1 => TermType::Port,
                2 => TermType::Ref,
                _ => TermType::Unknown,
            },
            _ => TermType::Unknown,
        }
    }

    #[inline(always)]
    pub fn is_atom(self) -> bool {
        self.get_type() == TermType::Atom
    }

    #[inline(always)]
    pub fn cold_handle_id(self) -> Option<dreamvm_core_heap::cold_resources::ColdHandleId> {
        let st = self.env.0.state.borrow();
        read_cold_handle_in_heap(&st.heap, self.raw)
    }

    #[inline(always)]
    pub fn is_binary(self) -> bool {
        self.get_type() == TermType::Binary
    }

    #[inline(always)]
    pub fn is_bitstring(self) -> bool {
        matches!(self.get_type(), TermType::Binary | TermType::Bitstring)
    }

    #[inline(always)]
    pub fn is_empty_list(self) -> bool {
        self.get_type() == TermType::EmptyList
    }

    #[inline(always)]
    pub fn is_fun(self) -> bool {
        self.get_type() == TermType::Fun
    }

    #[inline(always)]
    pub fn is_list(self) -> bool {
        matches!(self.get_type(), TermType::List | TermType::EmptyList)
    }

    #[inline(always)]
    pub fn is_map(self) -> bool {
        self.get_type() == TermType::Map
    }

    #[inline(always)]
    pub fn is_number(self) -> bool {
        matches!(self.get_type(), TermType::Integer | TermType::Float)
    }

    #[inline(always)]
    pub fn is_pid(self) -> bool {
        self.get_type() == TermType::Pid
    }

    #[inline(always)]
    pub fn is_port(self) -> bool {
        self.get_type() == TermType::Port
    }

    #[inline(always)]
    pub fn is_ref(self) -> bool {
        self.get_type() == TermType::Ref
    }

    #[inline(always)]
    pub fn is_tuple(self) -> bool {
        self.get_type() == TermType::Tuple
    }

    #[inline(always)]
    pub fn is_float(self) -> bool {
        self.get_type() == TermType::Float
    }

    #[inline(always)]
    pub fn is_integer(self) -> bool {
        self.get_type() == TermType::Integer
    }

    /// Exact Erlang equality (`=:=`).
    #[inline]
    pub fn eq_exact(self, other: Self) -> bool {
        if !core::ptr::eq(self.env.0, other.env.0) {
            return false;
        }
        let st = self.env.0.state.borrow();
        beam_eq_exact_in_heap(&st.heap, Some(st.atoms), self.raw, other.raw)
    }

    /// Arithmetic Erlang equality (`==`, where `1 == 1.0` and `+0.0 == -0.0`).
    #[inline]
    pub fn eq_arith(self, other: Self) -> bool {
        if !core::ptr::eq(self.env.0, other.env.0) {
            return false;
        }
        let st = self.env.0.state.borrow();
        beam_eq_arith_in_heap(&st.heap, Some(st.atoms), self.raw, other.raw)
    }

    /// Exact total Erlang ordering (`Integer < Float`, `-0.0 < +0.0`, consistent with `=:=`).
    #[inline]
    pub fn cmp_exact(self, other: Self) -> Ordering {
        assert!(
            core::ptr::eq(self.env.0, other.env.0),
            "cannot compare NifTerms from distinct Envs"
        );
        let st = self.env.0.state.borrow();
        beam_cmp_in_heap(&st.heap, Some(st.atoms), self.raw, other.raw, true)
    }

    /// Standard Erlang `<` / `>` / `==` comparison across all 11 Erlang term ranks (`exact = false`).
    #[inline]
    pub fn cmp_beam(self, other: Self) -> Ordering {
        assert!(
            core::ptr::eq(self.env.0, other.env.0),
            "cannot compare NifTerms from distinct Envs"
        );
        let st = self.env.0.state.borrow();
        beam_cmp_in_heap(&st.heap, Some(st.atoms), self.raw, other.raw, false)
    }

    pub fn atom_to_string(self) -> NifResult<String> {
        let id = self.raw.as_atom().ok_or(NifError::BadArg)?;
        self.env
            .0
            .state
            .borrow()
            .atoms
            .resolve(id)
            .ok_or(NifError::BadArg)
    }

    #[inline(always)]
    pub fn list_new_empty(env: Env<'a>) -> Self {
        Self {
            env,
            raw: RawWord::nil(),
        }
    }

    #[inline]
    pub fn into_list_iterator(self) -> NifResult<ListIterator<'a>> {
        ListIterator::new(self).ok_or(NifError::BadArg)
    }

    pub fn list_length(self) -> NifResult<usize> {
        let st = self.env.0.state.borrow();
        let mut cur = self.raw;
        let mut len = 0usize;
        while is_cons_word(cur) {
            let pair = st
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
                .ok_or(NifError::BadArg)?;
            len = len.checked_add(1).ok_or(NifError::BadArg)?;
            cur = pair[1];
        }
        if cur.is_nil() {
            Ok(len)
        } else {
            Err(NifError::BadArg)
        }
    }

    pub fn list_get_cell(self) -> NifResult<(NifTerm<'a>, NifTerm<'a>)> {
        let st = self.env.0.state.borrow();
        let pair = st
            .heap
            .object_tail(self.raw, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(NifError::BadArg)?;
        Ok((
            NifTerm {
                env: self.env,
                raw: pair[0],
            },
            NifTerm {
                env: self.env,
                raw: pair[1],
            },
        ))
    }

    pub fn list_reverse(self) -> NifResult<NifTerm<'a>> {
        let mut heads = Vec::new();
        {
            let st = self.env.0.state.borrow();
            let mut cur = self.raw;
            while is_cons_word(cur) {
                if heads.len() >= MAX_NIF_CONTAINER_LEN {
                    return Err(NifError::RaiseAtom("system_limit"));
                }
                let pair = st
                    .heap
                    .object_tail(cur, TAG_CONS)
                    .and_then(|s| s.get(..2))
                    .ok_or(NifError::BadArg)?;
                heads.push(pair[0]);
                cur = pair[1];
            }
            if !cur.is_nil() {
                return Err(NifError::BadArg);
            }
        }
        let mut st = self.env.0.state.borrow_mut();
        let mut acc = RawWord::nil();
        for h in heads {
            acc = st.heap.alloc_cons(h, acc);
        }
        Ok(NifTerm {
            env: self.env,
            raw: acc,
        })
    }

    pub fn tuple_arity(self) -> NifResult<usize> {
        if self.raw.0 == EMPTY_TUPLE_RAW {
            return Ok(0);
        }
        let st = self.env.0.state.borrow();
        let tail = st
            .heap
            .object_tail(self.raw, TAG_TUPLE)
            .ok_or(NifError::BadArg)?;
        let &hdr = tail.first().ok_or(NifError::BadArg)?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(NifError::BadArg);
        }
        Ok(RawWord::header_payload(hdr.0))
    }

    pub fn tuple_element(self, index_0based: usize) -> NifResult<NifTerm<'a>> {
        let st = self.env.0.state.borrow();
        let tail = st
            .heap
            .object_tail(self.raw, TAG_TUPLE)
            .ok_or(NifError::BadArg)?;
        let &hdr = tail.first().ok_or(NifError::BadArg)?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(NifError::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if index_0based >= arity {
            return Err(NifError::BadArg);
        }
        let elem = *tail.get(1 + index_0based).ok_or(NifError::BadArg)?;
        Ok(NifTerm {
            env: self.env,
            raw: elem,
        })
    }

    pub fn get_tuple(self) -> NifResult<Vec<NifTerm<'a>>> {
        if self.raw.0 == EMPTY_TUPLE_RAW {
            return Ok(Vec::new());
        }
        let st = self.env.0.state.borrow();
        let tail = st
            .heap
            .object_tail(self.raw, TAG_TUPLE)
            .ok_or(NifError::BadArg)?;
        let &hdr = tail.first().ok_or(NifError::BadArg)?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(NifError::BadArg);
        }
        let arity = RawWord::header_payload(hdr.0);
        if arity > MAX_NIF_CONTAINER_LEN {
            return Err(NifError::RaiseAtom("system_limit"));
        }
        let elems = tail.get(1..1 + arity).ok_or(NifError::BadArg)?;
        let mut out = Vec::with_capacity(arity);
        for &w in elems {
            out.push(NifTerm {
                env: self.env,
                raw: w,
            });
        }
        Ok(out)
    }

    /// Builds a tuple of `terms`. The arity is not checked: the caller must keep it
    /// within OTP's `MAX_ARITYVAL`, `(1 << 24) - 1` ([`crate::term_ops::MAX_TUPLE_ARITY`]).
    pub fn make_tuple(env: Env<'a>, terms: &[NifTerm<'a>]) -> NifTerm<'a> {
        if terms.is_empty() {
            return NifTerm {
                env,
                raw: RawWord::EMPTY_TUPLE,
            };
        }
        let mut raw_elems = Vec::with_capacity(terms.len());
        for t in terms {
            raw_elems.push(t.in_env(env).raw);
        }
        let raw = env.0.state.borrow_mut().heap.alloc_tuple(&raw_elems);
        NifTerm { env, raw }
    }

    pub fn map_new(env: Env<'a>) -> Self {
        let raw = {
            let mut st = env.0.state.borrow_mut();
            alloc_flatmap_pairs_raw(&mut st.heap, &[]).unwrap_or(RawWord::nil())
        };
        Self { env, raw }
    }

    pub fn map_from_arrays(
        env: Env<'a>,
        keys: &[NifTerm<'a>],
        vals: &[NifTerm<'a>],
    ) -> NifResult<Self> {
        if keys.len() != vals.len() {
            return Err(NifError::BadArg);
        }
        let n = keys.len();
        if n > MAX_NIF_CONTAINER_LEN {
            return Err(NifError::RaiseAtom("system_limit"));
        }
        if n == 0 {
            let mut st = env.0.state.borrow_mut();
            let raw =
                alloc_flatmap_pairs_raw(&mut st.heap, &[]).map_err(NifError::from_heap_err)?;
            return Ok(Self { env, raw });
        }
        if n <= MAX_FLATMAP_ARITY {
            let mut buf = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
            for (slot, (k, v)) in buf[..n].iter_mut().zip(keys.iter().zip(vals.iter())) {
                *slot = (k.in_env(env).raw, v.in_env(env).raw);
            }
            let mut st = env.0.state.borrow_mut();
            let slice = &mut buf[..n];
            if n > 1 {
                if slice.iter().all(|(k, _)| k.is_atom()) {
                    slice.sort_unstable_by_key(|(k, _)| k.0);
                    if slice
                        .array_windows::<2>()
                        .any(|[(a, _), (b, _)]| a.0 == b.0)
                    {
                        return Err(NifError::BadArg);
                    }
                } else if slice
                    .iter()
                    .all(|(k, _)| (k.0 & 0b110) == 0 && !k.is_atom())
                {
                    slice.sort_unstable_by(|(ka, _), (kb, _)| ka.immediate_key_cmp(*kb));
                    if slice
                        .array_windows::<2>()
                        .any(|[(a, _), (b, _)]| a.0 == b.0)
                    {
                        return Err(NifError::BadArg);
                    }
                } else {
                    slice.sort_by(|(a, _), (b, _)| {
                        beam_cmp_in_heap(&st.heap, Some(st.atoms), *a, *b, true)
                    });
                    if slice.array_windows::<2>().any(|[(a, _), (b, _)]| {
                        beam_eq_exact_in_heap(&st.heap, Some(st.atoms), *a, *b)
                    }) {
                        return Err(NifError::BadArg);
                    }
                }
            }
            let mut k_arr = [RawWord::nil(); MAX_FLATMAP_ARITY];
            let mut v_arr = [RawWord::nil(); MAX_FLATMAP_ARITY];
            for (i, &(k, v)) in slice.iter().enumerate() {
                k_arr[i] = k;
                v_arr[i] = v;
            }
            let flags = compute_flatmap_flags(&k_arr[..n]);
            let kt_word = alloc_flatmap_keys(&mut st.heap, &k_arr[..n]);
            let raw = alloc_flatmap_with_descriptor_raw(&mut st.heap, flags, kt_word, &v_arr[..n])
                .map_err(NifError::from_heap_err)?;
            return Ok(Self { env, raw });
        }
        let mut pairs = Vec::with_capacity(n);
        for (k, v) in keys.iter().zip(vals.iter()) {
            pairs.push((k.in_env(env).raw, v.in_env(env).raw));
        }
        let mut st = env.0.state.borrow_mut();
        let funs = st.atoms.fun_table();
        let mut hashed: Vec<(u64, usize)> = pairs
            .iter()
            .enumerate()
            .map(|(idx, &(k, _))| (dream_map_hash64(&st.heap, k, funs), idx))
            .collect();
        if has_duplicate_key(&st.heap, st.atoms, &pairs, &mut hashed) {
            return Err(NifError::BadArg);
        }
        let atoms = st.atoms;
        let raw = alloc_hamt_from_pairs(&mut st.heap, Some(atoms), &pairs);
        Ok(Self { env, raw })
    }

    pub fn map_size(self) -> NifResult<usize> {
        let st = self.env.0.state.borrow();
        dreamvm_core_heap::term_cmp::map_size(&st.heap, self.raw).ok_or(NifError::BadArg)
    }

    pub fn map_get(self, key: impl Encoder) -> NifResult<NifTerm<'a>> {
        let key_term = key.encode(self.env);
        let st = self.env.0.state.borrow();
        let val = map_lookup_in_state(&st.heap, st.atoms, self.raw, key_term.raw)?
            .ok_or(NifError::BadArg)?;
        Ok(NifTerm {
            env: self.env,
            raw: val,
        })
    }

    pub fn map_put(self, key: impl Encoder, value: impl Encoder) -> NifResult<NifTerm<'a>> {
        let key_term = key.encode(self.env);
        let val_term = value.encode(self.env);
        let mut st = self.env.0.state.borrow_mut();
        let raw = map_put_in_state(&mut st, self.raw, key_term.raw, val_term.raw)?;
        Ok(NifTerm { env: self.env, raw })
    }

    pub fn map_remove(self, key: impl Encoder) -> NifResult<NifTerm<'a>> {
        let key_term = key.encode(self.env);
        let mut st = self.env.0.state.borrow_mut();
        let mut pairs = collect_map_pairs_in_heap(&st.heap, self.raw)?;
        let orig_len = pairs.len();
        pairs.retain(|(k, _)| !beam_eq_exact_in_heap(&st.heap, Some(st.atoms), *k, key_term.raw));
        if pairs.len() == orig_len {
            return Ok(self);
        }
        let raw = build_map_from_unique_pairs(&mut st, pairs)?;
        Ok(NifTerm { env: self.env, raw })
    }

    pub fn map_update(self, key: impl Encoder, new_value: impl Encoder) -> NifResult<NifTerm<'a>> {
        let key_term = key.encode(self.env);
        let val_term = new_value.encode(self.env);
        let mut st = self.env.0.state.borrow_mut();
        let mut pairs = collect_map_pairs_in_heap(&st.heap, self.raw)?;
        let Some((_, slot)) = pairs
            .iter_mut()
            .find(|(k, _)| beam_eq_exact_in_heap(&st.heap, Some(st.atoms), *k, key_term.raw))
        else {
            return Err(NifError::BadArg);
        };
        *slot = val_term.raw;
        let raw = build_map_from_unique_pairs(&mut st, pairs)?;
        Ok(NifTerm { env: self.env, raw })
    }

    #[inline]
    pub fn into_map_iterator(self) -> NifResult<MapIterator<'a>> {
        MapIterator::new(self).ok_or(NifError::BadArg)
    }

    #[inline]
    pub fn into_binary(self) -> NifResult<NifBinary<'a>> {
        NifBinary::from_term(self)
    }

    #[inline]
    pub fn decode_as_binary(self) -> NifResult<NifBinary<'a>> {
        if self.is_binary() {
            NifBinary::from_term(self)
        } else {
            NifBinary::from_iolist(self)
        }
    }

    #[inline]
    pub fn into_bitstring(self) -> NifResult<NifBitstring<'a>> {
        NifBitstring::from_term(self)
    }

    pub fn try_get_resource<T: Any + Send + Sync + 'static>(self) -> Option<ResourceArc<T>> {
        ResourceArc::<T>::decode(self).ok()
    }

    /// Portable `erlang:phash2/1` value of this term. The atom table's read view stays open for
    /// the whole traversal because hashed atoms borrow their names from it.
    pub fn hash_phash2(self) -> NifResult<u32> {
        let st = self.env.0.state.borrow();
        let res = st.atoms.with_read_slice(|atom_slice| {
            let src = NifHashSource {
                heap: &st.heap,
                atoms: atom_slice,
                funs: st.atoms.fun_table(),
                root: self.raw,
            };
            make_hash2(&src)
        });
        // OTP `erlang:phash2/1` / `enif_hash(ERL_NIF_PHASH2)` is the low 27 bits of `make_hash2`.
        res.map(|o| o.hash & ((1 << 27) - 1))
            .map_err(|_| NifError::BadArg)
    }

    /// Salted, non-portable hash derived by mixing [`Self::hash_phash2`] with `salt`. Terms that
    /// share a portable hash also share this value for any salt, and a term the portable hash
    /// rejects hashes as if its portable value were `0`.
    pub fn hash_internal(self, salt: u32) -> u32 {
        let h = self.hash_phash2().unwrap_or(0);
        let mut z = ((h as u64) << 32) | (salt as u64);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }
}

// ============================================================================
// Iterative Map Helpers (`FlatMap` & `HAMT`, `TAG_OVERFLOW`-Safe)
// ============================================================================

fn collect_map_pairs_in_heap(
    heap: &HeapMut<'_>,
    map: RawWord,
) -> NifResult<Vec<(RawWord, RawWord)>> {
    dreamvm_core_heap::etf_wire::collect_map_pairs_iter(heap, map).ok_or(NifError::BadArg)
}

fn map_lookup_in_state(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    map: RawWord,
    key: RawWord,
) -> NifResult<Option<RawWord>> {
    let tail = heap.object_tail(map, TAG_BOXED).ok_or(NifError::BadArg)?;
    let &hdr_w = tail.first().ok_or(NifError::BadArg)?;
    match hdr_w.0 & HDR_SUBTAG_MASK {
        HDR_FLATMAP => {
            let arity = RawWord::header_payload(hdr_w.0);
            if arity == 0 {
                return Ok(None);
            }
            if arity > MAX_FLATMAP_ARITY {
                return Err(NifError::BadArg);
            }
            let &kt_word = tail.get(1).ok_or(NifError::BadArg)?;
            let kt_tail = heap
                .object_tail(kt_word, TAG_TUPLE)
                .ok_or(NifError::BadArg)?;
            let keys = kt_tail.get(1..1 + arity).ok_or(NifError::BadArg)?;
            let vals = tail.get(2..2 + arity).ok_or(NifError::BadArg)?;
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                if beam_eq_exact_in_heap(heap, Some(atoms), k, key) {
                    return Ok(Some(v));
                }
            }
            Ok(None)
        }
        // Every large map uses core-heap's 32-way CHAMP trie and its DREAM value hash.
        HDR_HAMT_NODE => {
            Ok(dreamvm_core_heap::hamt::hamt_get_in_heap(heap, Some(atoms), map, key).ok())
        }
        _ => Err(NifError::BadArg),
    }
}

fn map_put_in_state(
    st: &mut NifCallState<'_>,
    map: RawWord,
    key: RawWord,
    val: RawWord,
) -> NifResult<RawWord> {
    if is_immediate_word(key) {
        let all_imm_canon = {
            let tail = st
                .heap
                .object_tail(map, TAG_BOXED)
                .ok_or(NifError::BadArg)?;
            let &hdr = tail.first().ok_or(NifError::BadArg)?;
            match hdr.0 & HDR_SUBTAG_MASK {
                HDR_FLATMAP => {
                    let arity = RawWord::header_payload(hdr.0);
                    if arity == 0 {
                        true
                    } else if let Some(&kt_word) = tail.get(1)
                        && let Some(kt_tail) = st.heap.object_tail(kt_word, TAG_TUPLE)
                        && let Some(keys) = kt_tail.get(1..1 + arity)
                    {
                        keys.iter().all(|k| is_immediate_word(*k))
                            && keys
                                .array_windows::<2>()
                                .all(|[a, b]| a.immediate_key_cmp(*b).is_lt())
                    } else {
                        false
                    }
                }
                HDR_HAMT_NODE => collect_map_pairs_in_heap(&st.heap, map)?
                    .iter()
                    .all(|(k, _)| is_immediate_word(*k)),
                _ => return Err(NifError::BadArg),
            }
        };
        if all_imm_canon {
            return map_put_raw(&mut st.heap, Some(st.atoms), map, key, val)
                .map_err(NifError::from_heap_err);
        }
    }

    let mut pairs = collect_map_pairs_in_heap(&st.heap, map)?;
    if let Some((_, existing_val)) = pairs
        .iter_mut()
        .find(|(k, _)| beam_eq_exact_in_heap(&st.heap, Some(st.atoms), *k, key))
    {
        *existing_val = val;
        if flatmap_keys_word(&st.heap, map).is_some() {
            // The key set is unchanged, so the new version shares the keys tuple.
            let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
            return alloc_flatmap_sharing_keys(&mut st.heap, map, &vals)
                .map_err(NifError::from_heap_err);
        }
    } else {
        pairs.push((key, val));
    }
    build_map_from_unique_pairs(st, pairs)
}

fn build_map_from_unique_pairs(
    st: &mut NifCallState<'_>,
    pairs: Vec<(RawWord, RawWord)>,
) -> NifResult<RawWord> {
    if pairs.len() <= MAX_FLATMAP_ARITY {
        return alloc_flatmap_pairs_with_atoms_raw(&mut st.heap, Some(st.atoms), &pairs)
            .map_err(NifError::from_heap_err);
    }
    Ok(alloc_hamt_from_pairs(&mut st.heap, Some(st.atoms), &pairs))
}

impl NifError {
    #[inline(always)]
    const fn from_heap_err(err: HeapErr) -> Self {
        match err {
            HeapErr::SystemLimit => Self::RaiseAtom("system_limit"),
            _ => Self::BadArg,
        }
    }
}

// ============================================================================
// `ListIterator<'a>` & `MapIterator<'a>`
// ============================================================================

/// Zero-staging iterator over a BEAM list's cons spine (handles `TAG_OVERFLOW`).
pub struct ListIterator<'a> {
    env: Env<'a>,
    cursor: RawWord,
}

impl<'a> ListIterator<'a> {
    #[inline]
    pub fn new(term: NifTerm<'a>) -> Option<Self> {
        term.is_list().then_some(Self {
            env: term.env,
            cursor: term.raw,
        })
    }

    /// Fallible step returning `Err(NifError::BadArg)` if an improper tail is reached.
    pub fn next_checked(&mut self) -> NifResult<Option<NifTerm<'a>>> {
        if self.cursor.is_nil() {
            return Ok(None);
        }
        let st = self.env.0.state.borrow();
        let pair = st
            .heap
            .object_tail(self.cursor, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(NifError::BadArg)?;
        self.cursor = pair[1];
        Ok(Some(NifTerm {
            env: self.env,
            raw: pair[0],
        }))
    }
}

impl<'a> Iterator for ListIterator<'a> {
    type Item = NifTerm<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cursor.is_nil() {
            return None;
        }
        let st = self.env.0.state.borrow();
        if let Some(pair) = st
            .heap
            .object_tail(self.cursor, TAG_CONS)
            .and_then(|s| s.get(..2))
        {
            self.cursor = pair[1];
            return Some(NifTerm {
                env: self.env,
                raw: pair[0],
            });
        }
        panic!("list iterator found improper list");
    }
}

impl<'a> Decoder<'a> for ListIterator<'a> {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        Self::new(term).ok_or(NifError::BadArg)
    }
}

/// Double-ended iterator over `FlatMap` (`<= 32`) or `HAMT` (`> 32`) pairs (`TAG_OVERFLOW`-safe).
///
/// `new` walks the source heap once and eagerly collects every pair into an
/// owned `VecDeque`; iteration then pops from that buffer and never re-reads
/// the heap.
pub struct MapIterator<'a> {
    env: Env<'a>,
    pairs: VecDeque<(RawWord, RawWord)>,
}

impl<'a> MapIterator<'a> {
    pub fn new(map: NifTerm<'a>) -> Option<Self> {
        let st = map.env.0.state.borrow();
        let pairs = collect_map_pairs_in_heap(&st.heap, map.raw).ok()?;
        Some(Self {
            env: map.env,
            pairs: pairs.into(),
        })
    }
}

impl<'a> Iterator for MapIterator<'a> {
    type Item = (NifTerm<'a>, NifTerm<'a>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.pairs.pop_front().map(|(k, v)| {
            (
                NifTerm {
                    env: self.env,
                    raw: k,
                },
                NifTerm {
                    env: self.env,
                    raw: v,
                },
            )
        })
    }
}

impl DoubleEndedIterator for MapIterator<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.pairs.pop_back().map(|(k, v)| {
            (
                NifTerm {
                    env: self.env,
                    raw: k,
                },
                NifTerm {
                    env: self.env,
                    raw: v,
                },
            )
        })
    }
}

impl<'a> Decoder<'a> for MapIterator<'a> {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        Self::new(term).ok_or(NifError::BadArg)
    }
}

// ============================================================================
// Zero-Copy `NifBinary<'a>`, `NifBitstring<'a>`, `OwnedNifBinary`, `NewBinary<'a>`
// ============================================================================

/// Borrowed BEAM binary view. Zero-copy borrowing is the aligned,
/// already-shared case: a `RefcBin` (and byte-aligned `SubBin` over one)
/// whose backing is shared borrows it through a cloned `Arc`; `HeapBin`
/// bytes are copied into the call's pin arena. Inspecting a `Writable`
/// backing freezes the inspected window into a tracked shared box, and the
/// slot keeps that shared buffer only when the whole buffer was frozen, so
/// inspecting a writable prefix can copy on every call.
#[derive(Clone, Copy)]
pub struct NifBinary<'a> {
    bytes: &'a [u8],
    term: NifTerm<'a>,
}

impl Deref for NifBinary<'_> {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.bytes
    }
}

impl AsRef<[u8]> for NifBinary<'_> {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        self.bytes
    }
}

impl PartialEq for NifBinary<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for NifBinary<'_> {}

impl fmt::Debug for NifBinary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NifBinary")
            .field("len", &self.bytes.len())
            .finish()
    }
}

fn unpack_heap_bin_words<A: Allocator>(
    words: &[RawWord],
    byte_off: usize,
    byte_len: usize,
    alloc: A,
) -> Option<Vec<u8, A>> {
    let mut out = Vec::with_capacity_in(byte_len, alloc);
    for idx in 0..byte_len {
        let abs = byte_off + idx;
        let w = words.get(abs >> 3)?.0;
        out.push(((w >> ((abs & 7) * 8)) & 0xFF) as u8);
    }
    Some(out)
}

fn read_root_byte(heap: &HeapMut<'_>, orig_word: RawWord, abs_byte: usize) -> Option<u8> {
    let tail = heap.object_tail(orig_word, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let total = RawWord::header_payload(hdr);
            if abs_byte >= total {
                return None;
            }
            let w = tail.get(1 + (abs_byte >> 3))?.0;
            Some(((w >> ((abs_byte & 7) * 8)) & 0xFF) as u8)
        }
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            if abs_byte >= total {
                return None;
            }
            let bin_id = tail.get(1)?.0 as u32;
            heap.bins.get_slice(bin_id, total)?.get(abs_byte).copied()
        }
        _ => None,
    }
}

/// Pins the byte window `0..total_len` of refc backing `bin_id` for the call.
///
/// A `Shared` backing is borrowed by cloning its `Arc` (no byte copy); a
/// `Writable` backing is frozen first, which copies its prefix into a tracked
/// shared box (the slot itself only keeps that shared buffer when the whole
/// buffer was frozen).
fn pin_refc_arc<'a>(
    bins: &mut OffHeapBinTable,
    pins: &'a CallPinArena,
    bin_id: u32,
    total_len: usize,
) -> Option<&'a [u8]> {
    let slot = bins.slots.get(bin_id as usize)?;
    match slot.backing.as_ref()? {
        BinBacking::Shared(arc) => {
            let cloned = Arc::clone(arc);
            let slice = pins.pin_refc(PinnedRefc::Arc(cloned));
            slice.get(..total_len)
        }
        BinBacking::Writable(_) => {
            let arc = bins.freeze_to_shared(bin_id, total_len)?;
            let slice = pins.pin_refc(PinnedRefc::Arc(arc));
            slice.get(..total_len)
        }
    }
}

impl<'a> NifBinary<'a> {
    #[inline(always)]
    pub const fn as_slice(&self) -> &'a [u8] {
        self.bytes
    }

    /// Returns the inspected term rebranded to `env`. `env` must be this
    /// view's own environment: `NifTerm::in_env` panics on any other frame.
    #[inline]
    pub fn to_term<'other>(&self, env: Env<'other>) -> NifTerm<'other> {
        self.term.in_env(env)
    }

    #[inline]
    pub fn to_owned(&self) -> Option<OwnedNifBinary> {
        OwnedNifBinary::from_slice(self.bytes)
    }

    #[inline]
    pub fn from_owned(owned: OwnedNifBinary, env: Env<'a>) -> Self {
        let term = owned.release(env);
        Self::from_term(term).expect("released OwnedNifBinary is always a valid binary")
    }

    /// Inspects `term` as a binary (bit length a multiple of 8):
    /// - an already-shared `RefcBin` and byte-aligned `SubBin` over one borrow `&'a [u8]`
    ///   with **zero byte copy**; a `Writable` backing freezes the inspected window, and
    ///   because the slot keeps the shared buffer only when the whole buffer was frozen,
    ///   inspecting a writable prefix can copy on every call,
    /// - `HeapBin` (`<= 64 B`) unpacks and pins into `CallPinArena` (`OriginAlloc<Binary>`); larger
    ///   heap binaries unpack into an owned pinned buffer,
    /// - a `SubBin` whose **length** is a byte multiple but whose source **bit offset** is not is
    ///   reconstructed bit by bit into pinned storage,
    /// - bitstrings with `bit_len % 8 != 0` are rejected with `NifError::BadArg`.
    pub fn from_term(term: NifTerm<'a>) -> NifResult<Self> {
        let mut st = term.env.0.state.borrow_mut();
        let pins = &term.env.0.pins;
        let tail = st
            .heap
            .object_tail(term.raw, TAG_BOXED)
            .ok_or(NifError::BadArg)?;
        let hdr = tail.first().ok_or(NifError::BadArg)?.0;
        let bytes: &'a [u8] = match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let len = RawWord::header_payload(hdr);
                let data_words = len.div_ceil(8);
                let words = tail.get(1..1 + data_words).ok_or(NifError::BadArg)?;
                if len <= ON_HEAP_BIN_LIMIT {
                    let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                    for i in 0..len {
                        let w = words.get(i >> 3).map_or(0, |rw| rw.0);
                        if let Some(slot) = buf.get_mut(i) {
                            *slot = ((w >> ((i & 7) * 8)) & 0xFF) as u8;
                        }
                    }
                    pins.pin_small(buf.get(..len).unwrap_or(&[]))
                } else {
                    let tracked = unpack_heap_bin_words(words, 0, len, OriginAlloc::new())
                        .ok_or(NifError::BadArg)?;
                    pins.pin_refc(PinnedRefc::Owned(tracked.into_boxed_slice()))
                }
            }
            HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = tail.get(1).ok_or(NifError::BadArg)?.0 as u32;
                let _ = tail;
                pin_refc_arc(st.heap.bins, pins, bin_id, len).ok_or(NifError::BadArg)?
            }
            HDR_SUB_BIN => {
                let sub = tail.get(..4).ok_or(NifError::BadArg)?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem != 0 {
                    return Err(NifError::BadArg);
                }
                let orig = sub[1];
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                if bit_off_rem == 0 {
                    let orig_tail = st
                        .heap
                        .object_tail(orig, TAG_BOXED)
                        .ok_or(NifError::BadArg)?;
                    let orig_hdr = orig_tail.first().ok_or(NifError::BadArg)?.0;
                    match orig_hdr & HDR_SUBTAG_MASK {
                        HDR_REFC_BIN => {
                            let total = RawWord::header_payload(orig_hdr);
                            let end = byte_off.checked_add(byte_len).ok_or(NifError::BadArg)?;
                            if end > total {
                                return Err(NifError::BadArg);
                            }
                            let bin_id = orig_tail.get(1).ok_or(NifError::BadArg)?.0 as u32;
                            let _ = orig_tail;
                            let _ = tail;
                            let full = pin_refc_arc(st.heap.bins, pins, bin_id, total)
                                .ok_or(NifError::BadArg)?;
                            full.get(byte_off..end).ok_or(NifError::BadArg)?
                        }
                        HDR_HEAP_BIN => {
                            let total = RawWord::header_payload(orig_hdr);
                            let end = byte_off.checked_add(byte_len).ok_or(NifError::BadArg)?;
                            if end > total {
                                return Err(NifError::BadArg);
                            }
                            let words = orig_tail
                                .get(1..1 + total.div_ceil(8))
                                .ok_or(NifError::BadArg)?;
                            if byte_len <= ON_HEAP_BIN_LIMIT {
                                let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
                                for i in 0..byte_len {
                                    let abs = byte_off + i;
                                    let w = words.get(abs >> 3).map_or(0, |rw| rw.0);
                                    if let Some(slot) = buf.get_mut(i) {
                                        *slot = ((w >> ((abs & 7) * 8)) & 0xFF) as u8;
                                    }
                                }
                                pins.pin_small(buf.get(..byte_len).unwrap_or(&[]))
                            } else {
                                let tracked = unpack_heap_bin_words(
                                    words,
                                    byte_off,
                                    byte_len,
                                    OriginAlloc::new(),
                                )
                                .ok_or(NifError::BadArg)?;
                                pins.pin_refc(PinnedRefc::Owned(tracked.into_boxed_slice()))
                            }
                        }
                        _ => return Err(NifError::BadArg),
                    }
                } else {
                    // Byte-multiple unaligned bitstring (`bit_len_rem == 0 && bit_off_rem != 0`).
                    if byte_len == 0 {
                        return Ok(Self { bytes: &[], term });
                    }
                    let base_bit = byte_off
                        .checked_mul(8)
                        .and_then(|b| b.checked_add(bit_off_rem as usize))
                        .ok_or(NifError::BadArg)?;
                    // Each output byte combines two adjacent root bytes across
                    // the sub-byte offset; carrying the previous root byte
                    // reconstructs the window with only the output allocated.
                    let shift = (base_bit & 7) as u32;
                    let first_byte = base_bit >> 3;
                    let last_byte = first_byte.checked_add(byte_len).ok_or(NifError::BadArg)?;
                    let mut out: Vec<u8, OriginAlloc<Binary>> =
                        Vec::with_capacity_in(byte_len, OriginAlloc::new());
                    let mut prev =
                        read_root_byte(&st.heap, orig, first_byte).ok_or(NifError::BadArg)?;
                    for next_byte in first_byte + 1..=last_byte {
                        let next =
                            read_root_byte(&st.heap, orig, next_byte).ok_or(NifError::BadArg)?;
                        out.push((prev << shift) | (next >> (8 - shift)));
                        prev = next;
                    }
                    if out.len() <= ON_HEAP_BIN_LIMIT {
                        pins.pin_small(&out)
                    } else {
                        pins.pin_refc(PinnedRefc::Owned(out.into_boxed_slice()))
                    }
                }
            }
            _ => return Err(NifError::BadArg),
        };
        drop(st);
        Ok(Self { bytes, term })
    }

    /// Flattens an iolist or binary into a single `NifBinary<'a>` (`BadArg` on invalid iodata).
    ///
    /// The flattened bytes are released through `OwnedNifBinary::release`:
    /// at most 64 B land on the heap, and a larger result moves its tracked
    /// buffer into refcounted backing without another byte copy.
    pub fn from_iolist(term: NifTerm<'a>) -> NifResult<Self> {
        if term.is_binary() {
            // A shifted binary is copied, so even a lone binary meets the output cap.
            admit_iolist_fragment(&term.env.0.state.borrow().heap, term.raw, 0)?;
            return Self::from_term(term);
        }
        let env = term.env;
        let mut flat = Vec::new_in(OriginAlloc::new());
        let mut stack = vec![(term.raw, false)];
        {
            let st = env.0.state.borrow();
            while let Some((cur, is_head)) = stack.pop() {
                if cur.is_nil() {
                    continue;
                }
                if is_cons_word(cur) {
                    let pair = st
                        .heap
                        .object_tail(cur, TAG_CONS)
                        .and_then(|s| s.get(..2))
                        .ok_or(NifError::BadArg)?;
                    stack.push((pair[1], false));
                    stack.push((pair[0], true));
                    continue;
                }
                if is_head && let Some(byte_i) = cur.as_small() {
                    let b = u8::try_from(byte_i).map_err(|_| NifError::BadArg)?;
                    if flat.len() >= MAX_NIF_BINARY_BYTES {
                        return Err(NifError::RaiseAtom("system_limit"));
                    }
                    flat.push(b);
                    continue;
                }
                admit_iolist_fragment(&st.heap, cur, flat.len())?;
                drop(st);
                let bin = Self::from_term(NifTerm { env, raw: cur })?;
                flat.extend_from_slice(bin.as_slice());
                return finish_iolist_flatten(env, flat, stack);
            }
        }
        Ok(Self::from_owned(OwnedNifBinary(flat), env))
    }

    /// Returns the window `offset..offset+length` of this binary as a new view.
    ///
    /// The Rust-side `bytes` slice always borrows this view's pinned parent
    /// storage with zero copies. The returned BEAM term's ownership follows
    /// `extract_otp_bitstring_raw` instead: windows of at most
    /// `ON_HEAP_BIN_LIMIT` bytes (and empty windows) are materialized onto the
    /// heap, and only a larger window becomes a `HDR_SUB_BIN` descriptor that
    /// retains the parent.
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Self> {
        let end = offset.checked_add(length).ok_or(NifError::BadArg)?;
        let sub_slice = self.bytes.get(offset..end).ok_or(NifError::BadArg)?;
        let env = self.term.env;
        // `enif_make_sub_binary` builds through `erts_build_sub_bitstring`: a window
        // of at most `ERL_ONHEAP_BINARY_LIMIT` bytes is copied onto the heap, and only
        // a larger one keeps the parent binary alive.
        let sub_raw = {
            let mut st = env.0.state.borrow_mut();
            let bit_off = offset.checked_mul(8).ok_or(NifError::BadArg)?;
            let bit_len = length.checked_mul(8).ok_or(NifError::BadArg)?;
            extract_otp_bitstring_raw(&mut st.heap, self.term.raw, bit_off, bit_len)
                .map_err(NifError::from_heap_err)?
        };
        Ok(Self {
            bytes: sub_slice,
            term: NifTerm { env, raw: sub_raw },
        })
    }
}

/// Refuses an iolist fragment that would take the flattened output past
/// [`MAX_NIF_BINARY_BYTES`] before [`NifBinary::from_term`] pins, or for an unaligned
/// window copies, its bytes. A bitstring that is not whole bytes has no byte length to
/// admit; `from_term` rejects it.
fn admit_iolist_fragment(heap: &HeapMut<'_>, raw: RawWord, flat_len: usize) -> NifResult<()> {
    match unwrap_bit_window_in_heap(heap, raw) {
        Some((_, _, bits))
            if bits % 8 == 0 && flat_len.saturating_add(bits / 8) > MAX_NIF_BINARY_BYTES =>
        {
            Err(NifError::RaiseAtom("system_limit"))
        }
        _ => Ok(()),
    }
}

fn finish_iolist_flatten<'a>(
    env: Env<'a>,
    mut flat: Vec<u8, OriginAlloc<Binary>>,
    mut stack: Vec<(RawWord, bool)>,
) -> NifResult<NifBinary<'a>> {
    while let Some((cur, is_head)) = stack.pop() {
        if cur.is_nil() {
            continue;
        }
        let is_cons = is_cons_word(cur);
        if is_cons {
            let st = env.0.state.borrow();
            let pair = st
                .heap
                .object_tail(cur, TAG_CONS)
                .and_then(|s| s.get(..2))
                .ok_or(NifError::BadArg)?;
            stack.push((pair[1], false));
            stack.push((pair[0], true));
            continue;
        }
        if is_head && let Some(byte_i) = cur.as_small() {
            let b = u8::try_from(byte_i).map_err(|_| NifError::BadArg)?;
            if flat.len() >= MAX_NIF_BINARY_BYTES {
                return Err(NifError::RaiseAtom("system_limit"));
            }
            flat.push(b);
            continue;
        }
        admit_iolist_fragment(&env.0.state.borrow().heap, cur, flat.len())?;
        let bin = NifBinary::from_term(NifTerm { env, raw: cur })?;
        flat.extend_from_slice(bin.as_slice());
    }
    Ok(NifBinary::from_owned(OwnedNifBinary(flat), env))
}

/// Bit-level BEAM bitstring view exposing bit-granularity inspection (including `bit_len % 8 != 0`).
#[derive(Clone, Copy)]
pub struct NifBitstring<'a> {
    term: NifTerm<'a>,
    orig: RawWord,
    bit_offset: usize,
    bit_len: usize,
}

pub type Bitstring<'a> = NifBitstring<'a>;

impl<'a> NifBitstring<'a> {
    pub fn from_term(term: NifTerm<'a>) -> NifResult<Self> {
        let st = term.env.0.state.borrow();
        let tail = st
            .heap
            .object_tail(term.raw, TAG_BOXED)
            .ok_or(NifError::BadArg)?;
        let hdr = tail.first().ok_or(NifError::BadArg)?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => {
                let bytes = RawWord::header_payload(hdr);
                let bit_len = bytes.checked_mul(8).ok_or(NifError::BadArg)?;
                Ok(Self {
                    term,
                    orig: term.raw,
                    bit_offset: 0,
                    bit_len,
                })
            }
            HDR_SUB_BIN => {
                let sub = tail.get(..4).ok_or(NifError::BadArg)?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                let orig = sub[1];
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                let bit_offset = byte_off
                    .checked_mul(8)
                    .and_then(|b| b.checked_add(bit_off_rem as usize))
                    .ok_or(NifError::BadArg)?;
                let bit_len = byte_len
                    .checked_mul(8)
                    .and_then(|b| b.checked_add(bit_len_rem as usize))
                    .ok_or(NifError::BadArg)?;
                Ok(Self {
                    term,
                    orig,
                    bit_offset,
                    bit_len,
                })
            }
            _ => Err(NifError::BadArg),
        }
    }

    #[inline(always)]
    pub const fn bit_len(&self) -> usize {
        self.bit_len
    }

    #[inline(always)]
    pub const fn byte_len(&self) -> usize {
        self.bit_len.div_ceil(8)
    }

    /// `true` when this view's **length** is a whole number of bytes. This says
    /// nothing about the view's start offset within its root.
    #[inline(always)]
    pub const fn is_byte_aligned(&self) -> bool {
        (self.bit_len & 7) == 0
    }

    /// Returns the inspected term rebranded to `env`. `env` must be this
    /// view's own environment: `NifTerm::in_env` panics on any other frame.
    #[inline]
    pub fn to_term<'b>(&self, env: Env<'b>) -> NifTerm<'b> {
        self.term.in_env(env)
    }

    #[inline]
    pub fn as_binary(&self) -> Option<NifBinary<'a>> {
        NifBinary::from_term(self.term).ok()
    }

    pub fn bit_at(&self, rel_bit: usize) -> Option<u8> {
        if rel_bit >= self.bit_len {
            return None;
        }
        let abs_bit = self.bit_offset.checked_add(rel_bit)?;
        let st = self.term.env.0.state.borrow();
        let byte = read_root_byte(&st.heap, self.orig, abs_bit >> 3)?;
        Some((byte >> (7 - (abs_bit & 7))) & 1)
    }

    pub fn read_bits_u64(&self, rel_bit: usize, count: usize) -> Option<u64> {
        if count > 64 || rel_bit.checked_add(count)? > self.bit_len {
            return None;
        }
        let st = self.term.env.0.state.borrow();
        let mut acc = 0u64;
        for i in 0..count {
            let abs_bit = self.bit_offset + rel_bit + i;
            let byte = read_root_byte(&st.heap, self.orig, abs_bit >> 3)?;
            let bit = (byte >> (7 - (abs_bit & 7))) & 1;
            acc = (acc << 1) | (bit as u64);
        }
        Some(acc)
    }
}

/// Independently owned mutable binary tracked under `OriginAlloc<Binary>`.
/// `release(env)` transfers `> 64 B` buffers into `OffHeapBinTable` / `HDR_REFC_BIN` with **0 byte copies**.
pub struct OwnedNifBinary(Vec<u8, OriginAlloc<Binary>>);

impl Deref for OwnedNifBinary {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.0.as_slice()
    }
}

impl DerefMut for OwnedNifBinary {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut_slice()
    }
}

impl OwnedNifBinary {
    pub fn new(len: usize) -> Option<Self> {
        if len > MAX_NIF_BINARY_BYTES {
            return None;
        }
        let mut vec: Vec<u8, OriginAlloc<Binary>> = Vec::new_in(OriginAlloc::new());
        vec.try_reserve_exact(len).ok()?;
        vec.resize(len, 0);
        Some(Self(vec))
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_NIF_BINARY_BYTES {
            return None;
        }
        let mut vec: Vec<u8, OriginAlloc<Binary>> = Vec::new_in(OriginAlloc::new());
        vec.try_reserve_exact(bytes.len()).ok()?;
        vec.extend_from_slice(bytes);
        Some(Self(vec))
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }

    #[inline(always)]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.0.as_mut_slice()
    }

    pub fn realloc(&mut self, new_len: usize) -> bool {
        if new_len > MAX_NIF_BINARY_BYTES {
            return false;
        }
        if new_len > self.0.len() {
            let add = new_len - self.0.len();
            if self.0.try_reserve(add).is_err() {
                return false;
            }
            self.0.resize(new_len, 0);
        } else {
            self.0.truncate(new_len);
        }
        true
    }

    /// Releases this `OwnedNifBinary` into `env`:
    /// - `<= 64 B`: writes an inline `HDR_HEAP_BIN` straight into `Young` / `OverflowScratch` and drops `Vec`.
    /// - `> 64 B`: moves the `OriginAlloc<Binary>` buffer directly into `OffHeapBinTable` / `HDR_REFC_BIN` with **0 byte copies**!
    pub fn release<'a>(self, env: Env<'a>) -> NifTerm<'a> {
        let len = self.0.len();
        let mut st = env.0.state.borrow_mut();
        if len <= ON_HEAP_BIN_LIMIT {
            let raw = alloc_binary_raw(&mut st.heap, &self.0);
            return NifTerm { env, raw };
        }
        let boxed = TrackedBinBox::from(self.0);
        let shared = Arc::new(boxed);
        let bin_id = st.heap.bins.alloc_shared_arc(shared);
        st.heap.note_refc_bin_young(len);
        let top = st.heap.heap_alloc_refc_header(len, bin_id);
        NifTerm { env, raw: top }
    }
}

trait HeapAllocRefcExt {
    fn heap_alloc_refc_header(&mut self, byte_len: usize, bin_id: u32) -> RawWord;
}

impl HeapAllocRefcExt for HeapMut<'_> {
    fn heap_alloc_refc_header(&mut self, byte_len: usize, bin_id: u32) -> RawWord {
        let top = self.young_top;
        if let Some(end) = top.checked_add(2)
            && let Some(dst) = self.young.get_mut(top..end)
            && let Some((h, rest)) = dst.split_first_mut()
            && let Some(id_slot) = rest.first_mut()
        {
            *h = RawWord::refc_bin_header(byte_len);
            *id_slot = RawWord(bin_id as u64);
            self.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        self.overflow_mut().alloc_refc_bin(byte_len, bin_id)
    }
}

/// Mutable call-scoped binary builder backed by inline stack buffer (`<= 64 B`) or `OriginAlloc<Binary>`.
pub struct NewBinary<'a> {
    env: Env<'a>,
    buf: NewBinaryStorage,
}

enum NewBinaryStorage {
    Inline {
        buf: [u8; ON_HEAP_BIN_LIMIT],
        len: usize,
    },
    Owned(OwnedNifBinary),
}

impl<'a> NewBinary<'a> {
    pub fn new(env: Env<'a>, size: usize) -> NifResult<Self> {
        if size <= ON_HEAP_BIN_LIMIT {
            return Ok(Self {
                env,
                buf: NewBinaryStorage::Inline {
                    buf: [0u8; ON_HEAP_BIN_LIMIT],
                    len: size,
                },
            });
        }
        let owned = OwnedNifBinary::new(size).ok_or(NifError::RaiseAtom("system_limit"))?;
        Ok(Self {
            env,
            buf: NewBinaryStorage::Owned(owned),
        })
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match &self.buf {
            NewBinaryStorage::Inline { buf, len } => buf.get(..*len).unwrap_or(&[]),
            NewBinaryStorage::Owned(owned) => owned.as_slice(),
        }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        match &mut self.buf {
            NewBinaryStorage::Inline { buf, len } => buf.get_mut(..*len).unwrap_or(&mut []),
            NewBinaryStorage::Owned(owned) => owned.as_mut_slice(),
        }
    }
}

impl Deref for NewBinary<'_> {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for NewBinary<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl<'a> From<NewBinary<'a>> for NifTerm<'a> {
    fn from(nb: NewBinary<'a>) -> Self {
        match nb.buf {
            NewBinaryStorage::Inline { buf, len } => {
                let raw = alloc_binary_raw(
                    &mut nb.env.0.state.borrow_mut().heap,
                    buf.get(..len).unwrap_or(&[]),
                );
                NifTerm { env: nb.env, raw }
            }
            NewBinaryStorage::Owned(owned) => owned.release(nb.env),
        }
    }
}

// ============================================================================
// `OwnedEnv` (`DetachedArena`), `SavedTerm`, & `DetachedTermSlab`
// ============================================================================

static NEXT_DETACHED_ARENA_ID: AtomicU64 = AtomicU64::new(1);

/// Opaque handle to a term stored inside an `OwnedEnv`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedTerm {
    root: RawWord,
    arena_id: u64,
    generation: u64,
}

impl SavedTerm {
    #[inline]
    pub fn load<'a>(&self, env: Env<'a>) -> NifResult<NifTerm<'a>> {
        env.load(self)
    }
}

/// Self-contained `SPACE_DETACHED` (`0b11`) slab ready to drop into an actor's mailbox
/// or inspect directly via `TurnRead`. Tracks `OriginAlloc<Processes>` and `OriginAlloc<Binary>`.
pub struct DetachedTermSlab {
    pub words: ProcWordVec,
    pub bins: OffHeapBinTable,
    /// Custody of the cold handles in `words`; a heap the slab is copied into takes its own.
    pub cold_refs: Vec<ColdRef>,
    pub root: RawWord,
    kept_handles: Option<KeptHandleMap>,
    atoms: Option<Arc<AtomTable>>,
}

impl DetachedTermSlab {
    /// Copies `raw` out of a turn/BIF `HeapMut` into a self-contained `SPACE_DETACHED` slab.
    pub fn from_heap(src: &HeapMut<'_>, raw: RawWord) -> NifResult<Self> {
        let mut slab = Self {
            words: Vec::new_in(OriginAlloc::new()),
            bins: OffHeapBinTable::new(),
            cold_refs: Vec::new(),
            root: RawWord::nil(),
            kept_handles: None,
            atoms: None,
        };
        let root = copy_dag_iterative(
            CopySrc::State(src, None),
            raw,
            CopyDst::Slab(&mut slab),
            None,
        )?;
        slab.root = root;
        Ok(slab)
    }

    pub fn with_turn_read<R>(
        &self,
        lit: &[RawWord],
        f: impl for<'turn> FnOnce(&TurnRead<'_, 'turn>, BrandWord<'turn>) -> R,
    ) -> R {
        let read = TurnRead::new([&[], &[], lit, &self.words], &self.bins);
        let root = BrandWord::from_raw_unchecked_brand(self.root);
        f(&read, root)
    }

    /// Copies this detached slab into a target `HeapMut` (`SPACE_YOUNG` / `OverflowScratch`).
    /// A binary that spans its whole shared off-heap backing shares that `Arc`; a prefix or
    /// writable backing is copied into new backing.
    pub fn copy_into_heap(&self, dst: &mut HeapMut<'_>) -> NifResult<RawWord> {
        let mut dummy_kept = None;
        copy_dag_iterative(
            CopySrc::Slab(self),
            self.root,
            CopyDst::heap(dst, &mut dummy_kept),
            None,
        )
    }

    /// Copies this detached slab into a target `Env<'a>`. The slab keeps its `ResourceArc`
    /// keep-refs, and `env` retains its own references to the copied handles. Off-heap
    /// binaries share or copy their backing as in [`Self::copy_into_heap`].
    pub fn copy_into_env<'a>(&self, env: Env<'a>) -> NifResult<NifTerm<'a>> {
        let mut dst_st = env.0.state.borrow_mut();
        let NifCallState {
            ref mut heap,
            atoms: dst_atoms,
            ref mut kept_handles,
            ..
        } = *dst_st;
        let atom_remap = self
            .atoms
            .as_deref()
            .filter(|src_atoms| src_atoms.table_id() != dst_atoms.table_id())
            .map(|src_atoms| (src_atoms, dst_atoms));
        let root = copy_dag_iterative(
            CopySrc::Slab(self),
            self.root,
            CopyDst::heap(heap, kept_handles),
            atom_remap,
        )?;
        Ok(NifTerm { env, raw: root })
    }
}

/// Off-scheduler `Send` NIF environment backed by `OriginAlloc<Processes>` (`DetachedArena`).
/// Allows OS threads / Tokio tasks without an `Actor` to build arbitrary Erlang terms,
/// save/load across `run` calls, retain `ResourceArc<T>` keep-refs, and extract a
/// `SPACE_DETACHED` `DetachedTermSlab` with `0` leaked bytes on `clear` or `Drop`.
pub struct DetachedArena {
    words: ProcWordVec,
    young_top: usize,
    old: ProcWordVec,
    lit: LiteralSnapshot,
    bins: OffHeapBinTable,
    cold: ColdCustodyTable,
    bin_vheap_young: usize,
    bin_vheap_limit: usize,
    needs_gc: bool,
    overflow: Option<OverflowScratch>,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
    kept_handles: Option<KeptHandleMap>,
    arena_id: u64,
    generation: u64,
}

pub type OwnedEnv = DetachedArena;

impl Default for DetachedArena {
    fn default() -> Self {
        Self::new()
    }
}

impl DetachedArena {
    pub fn new() -> Self {
        Self::with_atoms(Arc::new(AtomTable::with_bootstrap()))
    }

    pub fn with_atoms(atoms: Arc<AtomTable>) -> Self {
        Self {
            words: Vec::new_in(OriginAlloc::new()),
            young_top: 0,
            old: Vec::new_in(OriginAlloc::new()),
            lit: LiteralSnapshot::empty(),
            bins: OffHeapBinTable::new(),
            cold: ColdCustodyTable::new(),
            bin_vheap_young: 0,
            bin_vheap_limit: DEFAULT_BIN_VHEAP_LIMIT,
            needs_gc: false,
            overflow: None,
            atoms,
            resources: None,
            kept_handles: None,
            arena_id: NEXT_DETACHED_ARENA_ID.fetch_add(1, AtomicOrdering::Relaxed),
            generation: 1,
        }
    }

    pub fn with_atoms_and_resources(
        atoms: Arc<AtomTable>,
        resources: Arc<SharedColdResourceTable>,
    ) -> Self {
        let mut arena = Self::with_atoms(atoms);
        arena.resources = Some(resources);
        arena
    }

    #[inline(always)]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.atoms
    }

    fn ensure_initial_capacity(&mut self, min_words: usize) {
        if self.words.len() < min_words {
            self.words.resize(min_words, RawWord(0));
        }
    }

    /// Executes `f(env)` against this off-heap `DetachedArena`, preserving `OriginAlloc` accounting.
    pub fn run<R>(&mut self, f: impl for<'a> FnOnce(Env<'a>) -> R) -> R {
        self.ensure_initial_capacity(128);
        let resources = match &self.resources {
            Some(shared) => ResourceTableRef::Shared(shared.as_ref()),
            None => ResourceTableRef::None,
        };
        let young_top_slot = &mut self.young_top;
        let bin_vheap_slot = &mut self.bin_vheap_young;
        let needs_gc_slot = &mut self.needs_gc;
        let overflow_slot = &mut self.overflow;
        let kept_slot = &mut self.kept_handles;
        let kept_moved = kept_slot.take();
        let heap = HeapMut {
            young: self.words.as_mut_slice(),
            young_top: *young_top_slot,
            old: self.old.as_slice(),
            lit: &self.lit,
            bins: &mut self.bins,
            cold: &mut self.cold,
            bin_vheap_young: *bin_vheap_slot,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: *needs_gc_slot,
            overflow: overflow_slot.take(),
            old_writes: None,
            lit_upgrade: None,
        };
        let frame = NifEnvFrame {
            state: RefCell::new(NifCallState {
                heap,
                atoms: &self.atoms,
                resources,
                self_pid: None,
                badarg_marked: false,
                owned_arena: Some((self.arena_id, self.generation)),
                kept_handles: kept_moved,
                _brand: PhantomData,
            }),
            pins: CallPinArena::new(),
        };
        let guard = DropGuard::new(
            (
                young_top_slot,
                bin_vheap_slot,
                needs_gc_slot,
                overflow_slot,
                kept_slot,
                &frame,
            ),
            |(yt, bv, ng, ov, kept_out, frame_ref)| {
                let mut st = frame_ref.state.borrow_mut();
                *yt = st.heap.young_top;
                *bv = st.heap.bin_vheap_young;
                *ng = st.heap.needs_gc;
                *ov = st.heap.overflow.take();
                *kept_out = st.kept_handles.take();
            },
        );
        let out = f(Env(&frame));
        drop(guard);
        out
    }

    /// Copies `term` from any `Env` into this arena's storage, retaining its `ResourceArc`
    /// keep-refs, and returns a token valid until the next [`Self::clear`]. Inside a `run`
    /// frame of this arena, the frame-local `Env::save` records the term without copying.
    pub fn save(&mut self, term: NifTerm<'_>) -> NifResult<SavedTerm> {
        self.ensure_initial_capacity(64);
        let src_st = term.env.0.state.borrow();
        let generation = self.generation;
        let young_top_slot = &mut self.young_top;
        let bin_vheap_slot = &mut self.bin_vheap_young;
        let needs_gc_slot = &mut self.needs_gc;
        let overflow_slot = &mut self.overflow;
        let kept_slot = &mut self.kept_handles;
        let dst_heap = HeapMut {
            young: self.words.as_mut_slice(),
            young_top: *young_top_slot,
            old: self.old.as_slice(),
            lit: &self.lit,
            bins: &mut self.bins,
            cold: &mut self.cold,
            bin_vheap_young: *bin_vheap_slot,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: *needs_gc_slot,
            overflow: overflow_slot.take(),
            old_writes: None,
            lit_upgrade: None,
        };
        let mut guard = DropGuard::new(
            (
                young_top_slot,
                bin_vheap_slot,
                needs_gc_slot,
                overflow_slot,
                dst_heap,
            ),
            |(yt, bv, ng, ov, mut heap_slot)| {
                *yt = heap_slot.young_top;
                *bv = heap_slot.bin_vheap_young;
                *ng = heap_slot.needs_gc;
                *ov = heap_slot.overflow.take();
            },
        );
        let atom_remap = (src_st.atoms.table_id() != self.atoms.table_id())
            .then_some((src_st.atoms, self.atoms.as_ref()));
        let root = copy_dag_iterative(
            CopySrc::State(&src_st.heap, src_st.kept_handles.as_ref()),
            term.raw,
            CopyDst::heap(&mut guard.4, kept_slot),
            atom_remap,
        )?;
        drop(guard);
        Ok(SavedTerm {
            root,
            arena_id: self.arena_id,
            generation,
        })
    }

    /// Copies `saved` into another `Env<'a>`. A token from another arena or from before the
    /// last [`Self::clear`] is rejected with `BadArg`. Inside a `run` frame of this arena,
    /// read a token with the frame-local `Env::load` instead.
    pub fn load<'a>(&self, saved: &SavedTerm, env: Env<'a>) -> NifResult<NifTerm<'a>> {
        if saved.arena_id != self.arena_id || saved.generation != self.generation {
            return Err(NifError::BadArg);
        }
        let mut dst_st = env.0.state.borrow_mut();
        let NifCallState {
            ref mut heap,
            atoms: dst_atoms,
            ref mut kept_handles,
            ..
        } = *dst_st;
        let atom_remap = (self.atoms.table_id() != dst_atoms.table_id())
            .then_some((self.atoms.as_ref(), dst_atoms));
        let root = copy_dag_iterative(
            CopySrc::Arena(self),
            saved.root,
            CopyDst::heap(heap, kept_handles),
            atom_remap,
        )?;
        Ok(NifTerm { env, raw: root })
    }

    /// Extracts `saved` into a self-contained `SPACE_DETACHED` `DetachedTermSlab` and clears this `OwnedEnv`
    /// (`0` `OriginAlloc<Processes>` / `OriginAlloc<Binary>` bytes retained after `extract_detached`).
    pub fn extract_detached(&mut self, saved: &SavedTerm) -> NifResult<DetachedTermSlab> {
        if saved.arena_id != self.arena_id || saved.generation != self.generation {
            return Err(NifError::BadArg);
        }
        let mut slab = DetachedTermSlab {
            words: Vec::new_in(OriginAlloc::new()),
            bins: OffHeapBinTable::new(),
            cold_refs: Vec::new(),
            root: RawWord::nil(),
            kept_handles: None,
            atoms: Some(Arc::clone(&self.atoms)),
        };
        let root = copy_dag_iterative(
            CopySrc::Arena(self),
            saved.root,
            CopyDst::Slab(&mut slab),
            None,
        )?;
        slab.root = root;
        self.clear();
        Ok(slab)
    }

    /// Releases this arena's term words, off-heap binaries, cold custody, and `ResourceArc`
    /// keep-refs, and invalidates every outstanding `SavedTerm`. The shared atom table,
    /// literal snapshot, and resource table handles stay with the arena.
    pub fn clear(&mut self) {
        self.words = Vec::new_in(OriginAlloc::new());
        self.old = Vec::new_in(OriginAlloc::new());
        self.bins = OffHeapBinTable::new();
        self.cold = ColdCustodyTable::new();
        self.overflow = None;
        self.young_top = 0;
        self.bin_vheap_young = 0;
        self.needs_gc = false;
        self.kept_handles = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

// ============================================================================
// Iterative Zero-Recursion DAG Copier (`HeapMut` / `DetachedArena` / `DetachedTermSlab`)
// ============================================================================

enum CopySrc<'a, 'h> {
    State(&'a HeapMut<'h>, Option<&'a KeptHandleMap>),
    Arena(&'a DetachedArena),
    Slab(&'a DetachedTermSlab),
}

impl CopySrc<'_, '_> {
    fn object_tail(&self, raw: RawWord, expected_ptr_tag: u64) -> Option<&[RawWord]> {
        match self {
            Self::State(heap, _) => heap.object_tail(raw, expected_ptr_tag),
            Self::Arena(arena) => {
                let tag = raw.0 & TAG_MASK;
                if tag == expected_ptr_tag {
                    let idx = (raw.0 >> 5) as usize;
                    let slice = match ((raw.0 >> 3) as usize) & 0b11 {
                        SPACE_YOUNG => arena.words.get(..arena.young_top)?,
                        SPACE_OLD => &arena.old,
                        SPACE_LITERAL => &arena.lit,
                        _ => return None,
                    };
                    slice.get(idx..)
                } else if let Some((orig, idx)) = raw.as_overflow_ref() {
                    if orig != expected_ptr_tag {
                        return None;
                    }
                    arena.overflow.as_ref()?.words.get(idx..)
                } else {
                    None
                }
            }
            Self::Slab(slab) => {
                if (raw.0 & TAG_MASK) != expected_ptr_tag {
                    return None;
                }
                if raw.ptr_space() != SPACE_DETACHED {
                    return None;
                }
                slab.words.get(raw.ptr_index()..)
            }
        }
    }

    /// The cursor word of the `SPACE_OLD` match context `raw`, which sees an advance
    /// still queued in the source scope's `old_writes`. The object's own words hold the
    /// cursor from before it.
    fn queued_match_cursor(&self, raw: RawWord) -> Option<RawWord> {
        match self {
            Self::State(heap, _)
                if (raw.0 & TAG_MASK) == TAG_BOXED && raw.ptr_space() == SPACE_OLD =>
            {
                heap.read_old_word(raw.ptr_index() + 2)
            }
            _ => None,
        }
    }

    fn clone_shared_bin(&self, bin_id: u32, byte_len: usize) -> Option<Arc<TrackedBinBox>> {
        let bins = match self {
            Self::State(heap, _) => &*heap.bins,
            Self::Arena(arena) => &arena.bins,
            Self::Slab(slab) => &slab.bins,
        };
        let slot = bins.slots.get(bin_id as usize)?;
        match slot.backing.as_ref()? {
            BinBacking::Shared(arc) => {
                if byte_len == arc.len() {
                    Some(Arc::clone(arc))
                } else {
                    Some(Arc::new(arc.prefix(byte_len)?))
                }
            }
            BinBacking::Writable(vec) => {
                Some(Arc::new(alloc_tracked_bin_box(vec.get(..byte_len)?)))
            }
        }
    }

    /// Calls `f` with each custody the source holds for the handle `(slot_idx, generation)`
    /// stored at `word`.
    fn each_cold_carrier(
        &self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        match self {
            Self::State(heap, _) => {
                for_each_cold_carrier(heap.lit, heap.cold, word, slot_idx, generation, f);
            }
            Self::Arena(arena) => {
                for_each_cold_carrier(&arena.lit, &arena.cold, word, slot_idx, generation, f);
            }
            Self::Slab(slab) => slab
                .cold_refs
                .iter()
                .filter(|c| c.id().slot_idx == slot_idx && c.id().generation == generation)
                .for_each(f),
        }
    }

    fn kept_handle(&self, slot_idx: u32, generation: u32) -> Option<Arc<dyn Any + Send + Sync>> {
        match self {
            Self::State(_, kept) => (*kept)?.get(&(slot_idx, generation)).cloned(),
            Self::Arena(arena) => arena
                .kept_handles
                .as_ref()?
                .get(&(slot_idx, generation))
                .cloned(),
            Self::Slab(slab) => slab
                .kept_handles
                .as_ref()?
                .get(&(slot_idx, generation))
                .cloned(),
        }
    }
}

impl RawWordSource for CopySrc<'_, '_> {
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]> {
        self.object_tail(word, expected_tag)
    }

    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]> {
        let bins = match self {
            Self::State(heap, _) => &*heap.bins,
            Self::Arena(arena) => &arena.bins,
            Self::Slab(slab) => &slab.bins,
        };
        let slot = bins.slots.get(bin_id as usize)?;
        match slot.backing.as_ref()? {
            BinBacking::Shared(arc) => arc.get(..byte_len),
            BinBacking::Writable(vec) => vec.get(..byte_len),
        }
    }
}

enum CopyDst<'a, 'b> {
    Heap {
        heap: &'a mut HeapMut<'b>,
        kept: &'a mut Option<KeptHandleMap>,
        /// The keep-refs this copy added to `kept`, which a failed copy takes back.
        kept_added: Vec<(u32, u32)>,
    },
    Slab(&'a mut DetachedTermSlab),
}

impl<'a, 'b> CopyDst<'a, 'b> {
    fn heap(heap: &'a mut HeapMut<'b>, kept: &'a mut Option<KeptHandleMap>) -> Self {
        Self::Heap {
            heap,
            kept,
            kept_added: Vec::new(),
        }
    }

    /// Where a heap destination stands before a copy.
    fn mark(&self) -> Option<HeapCheckpoint> {
        match self {
            Self::Heap { heap, .. } => Some(heap.checkpoint()),
            // A slab is the copy's own product; a failed copy drops it.
            Self::Slab(_) => None,
        }
    }

    /// Returns a heap destination to `mark` after a failed copy: the words, off-heap
    /// binary slots, cold custody, binary pressure and keep-refs the copy took are
    /// released now, so a destination that never collects leaks nothing.
    fn rollback(&mut self, mark: HeapCheckpoint) {
        let Self::Heap {
            heap,
            kept,
            kept_added,
        } = self
        else {
            return;
        };
        heap.rewind(mark);
        if let Some(map) = kept.as_mut() {
            for key in kept_added.drain(..) {
                map.remove(&key);
            }
        }
    }

    fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        match self {
            Self::Heap { heap, .. } => heap.alloc_cons(head, tail),
            Self::Slab(slab) => {
                let idx = slab.words.len();
                slab.words.push(head);
                slab.words.push(tail);
                RawWord::direct(TAG_CONS, SPACE_DETACHED, idx)
            }
        }
    }

    fn alloc_refc(&mut self, byte_len: usize, shared: Arc<TrackedBinBox>) -> RawWord {
        match self {
            Self::Heap { heap, .. } => {
                let bin_id = heap.bins.alloc_shared_arc(shared);
                heap.note_refc_bin_young(byte_len);
                heap.heap_alloc_refc_header(byte_len, bin_id)
            }
            Self::Slab(slab) => {
                let bin_id = slab.bins.alloc_shared_arc(shared);
                let idx = slab.words.len();
                slab.words.push(RawWord::refc_bin_header(byte_len));
                slab.words.push(RawWord(bin_id as u64));
                RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
            }
        }
    }

    fn retain_cold(&mut self, cold: &ColdRef) {
        match self {
            Self::Heap { heap, .. } => heap.cold.insert_clone(cold),
            Self::Slab(slab) => {
                if !slab.cold_refs.iter().any(|c| c.same_custody(cold)) {
                    slab.cold_refs.push(cold.clone());
                }
            }
        }
    }

    fn retain_kept(&mut self, slot_idx: u32, generation: u32, keep: Arc<dyn Any + Send + Sync>) {
        match self {
            Self::Heap {
                kept, kept_added, ..
            } => {
                if let std::collections::hash_map::Entry::Vacant(slot) = kept
                    .get_or_insert_with(HashMap::new)
                    .entry((slot_idx, generation))
                {
                    slot.insert(keep);
                    kept_added.push((slot_idx, generation));
                }
            }
            Self::Slab(slab) => {
                slab.kept_handles
                    .get_or_insert_with(HashMap::new)
                    .entry((slot_idx, generation))
                    .or_insert(keep);
            }
        }
    }

    /// Allocates one object; only `words[traced]` hold terms, so only they can
    /// be overflow references that force the object into overflow scratch.
    /// Untraced payload (such as heap-binary bytes) is data whatever its bits.
    fn alloc_words(
        &mut self,
        ptr_tag: u64,
        words: &[RawWord],
        traced: core::ops::Range<usize>,
    ) -> RawWord {
        match self {
            Self::Heap { heap, .. } => {
                let any_ov = words
                    .get(traced)
                    .is_some_and(|terms| terms.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW));
                let top = heap.young_top;
                if !any_ov
                    && let Some(end) = top.checked_add(words.len())
                    && let Some(dst) = heap.young.get_mut(top..end)
                {
                    dst.copy_from_slice(words);
                    heap.young_top = end;
                    return RawWord::direct(ptr_tag, SPACE_YOUNG, top);
                }
                let ov = heap.overflow_mut();
                let idx = ov.words.len();
                ov.words.extend_from_slice(words);
                RawWord::overflow_ref(ptr_tag, idx)
            }
            Self::Slab(slab) => {
                let idx = slab.words.len();
                slab.words.extend_from_slice(words);
                RawWord::direct(ptr_tag, SPACE_DETACHED, idx)
            }
        }
    }
}

/// Whether two of `pairs`' keys are exactly equal, given each key's `(hash, index)`.
/// Equal keys hash alike, so a duplicate is only searched for within a run of equal
/// hashes: each run is ordered by exact term order and only keys that order together
/// are compared, which stays `O(n log n)` however many distinct keys collide.
fn has_duplicate_key(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    pairs: &[(RawWord, RawWord)],
    hashed: &mut [(u64, usize)],
) -> bool {
    hashed.sort_unstable();
    hashed.chunk_by_mut(|a, b| a.0 == b.0).any(|run| {
        if run.len() < 2 {
            return false;
        }
        let order = |a: &(u64, usize), b: &(u64, usize)| {
            beam_cmp_in_heap(heap, Some(atoms), pairs[a.1].0, pairs[b.1].0, true)
        };
        run.sort_by(order);
        // Distinct keys can still compare equal in term order (two match contexts over
        // one binary), which may separate exactly equal keys: `[A, B, A]`. Each maximal
        // sub-run of order-equal keys is therefore checked pairwise; a sub-run of one
        // key costs nothing.
        run.chunk_by(|a, b| order(a, b) == Ordering::Equal)
            .any(|equal| {
                equal.iter().enumerate().any(|(i, a)| {
                    equal[i + 1..].iter().any(|b| {
                        beam_eq_exact_in_heap(heap, Some(atoms), pairs[a.1].0, pairs[b.1].0)
                    })
                })
            })
    })
}

#[inline(always)]
fn src_node_key(w: RawWord) -> (u8, usize) {
    if let Some((orig, idx)) = w.as_overflow_ref() {
        (0x80 | (orig as u8), idx)
    } else {
        (w.ptr_space() as u8, w.ptr_index())
    }
}

enum CopyWork {
    Visit(RawWord),
    BuildCons((u8, usize)),
    BuildCompound {
        ptr_tag: u64,
        key: (u8, usize),
        words: Vec<RawWord>,
        traced_start: usize,
        traced_end: usize,
    },
    BuildRemappedMap {
        key: (u8, usize),
        is_hamt: bool,
        pair_count: usize,
    },
}

#[inline]
fn remap_atom_id(atom_id: u32, src_atoms: &AtomTable, dst_atoms: &AtomTable) -> NifResult<u32> {
    src_atoms
        .with_str(atom_id, |name| {
            dst_atoms
                .try_intern(name)
                .map_err(|_| NifError::RaiseAtom("system_limit"))
        })
        .ok_or(NifError::BadArg)?
}

#[inline]
fn remap_immediate_word(
    w: RawWord,
    atom_remap: Option<(&AtomTable, &AtomTable)>,
) -> NifResult<RawWord> {
    if let Some((src_atoms, dst_atoms)) = atom_remap
        && let Some(atom_id) = w.as_atom()
    {
        return Ok(RawWord::atom(remap_atom_id(atom_id, src_atoms, dst_atoms)?));
    }
    Ok(w)
}

fn remap_packed_header_words(
    hdr: u64,
    words: &mut [RawWord],
    src_atoms: &AtomTable,
    dst_atoms: &AtomTable,
) -> NifResult<()> {
    let subtag = hdr & HDR_SUBTAG_MASK;
    if subtag == HDR_CLOSURE
        && let Some(word1) = words.get_mut(1)
    {
        let flags = ((hdr >> 7) & 0xFF) as u8;
        let packed = word1.0;
        if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
            let new_mod = remap_atom_id((packed >> 32) as u32, src_atoms, dst_atoms)?;
            let new_fun = remap_atom_id(packed as u32, src_atoms, dst_atoms)?;
            *word1 = RawWord(((new_mod as u64) << 32) | (new_fun as u64));
        } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
            let new_mod = remap_atom_id((packed >> 32) as u32, src_atoms, dst_atoms)?;
            *word1 = RawWord(((new_mod as u64) << 32) | (packed & 0xFFFF_FFFF));
        } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 || (flags & CLOSURE_FLAG_HAS_MOD_ID) == 0 {
            let new_mod = remap_atom_id(packed as u32, src_atoms, dst_atoms)?;
            *word1 = RawWord((packed & 0xFFFF_FFFF_0000_0000) | (new_mod as u64));
        }
    } else if subtag == HDR_NATIVE_REC
        && let Some(word1) = words.get_mut(1)
    {
        let packed = word1.0;
        let new_mod = remap_atom_id((packed >> 32) as u32, src_atoms, dst_atoms)?;
        let new_rec = remap_atom_id(packed as u32, src_atoms, dst_atoms)?;
        *word1 = RawWord(((new_mod as u64) << 32) | (new_rec as u64));
    }
    Ok(())
}

/// Copies `root` from `src` into `dst`. A failure leaves a heap destination at the
/// allocation state it had (see [`CopyDst::rollback`]).
fn copy_dag_iterative(
    src: CopySrc<'_, '_>,
    root: RawWord,
    mut dst: CopyDst<'_, '_>,
    atom_remap: Option<(&AtomTable, &AtomTable)>,
) -> NifResult<RawWord> {
    let mark = dst.mark();
    let copied = copy_dag_walk(src, root, &mut dst, atom_remap);
    if copied.is_err()
        && let Some(mark) = mark
    {
        dst.rollback(mark);
    }
    copied
}

fn copy_dag_walk(
    src: CopySrc<'_, '_>,
    root: RawWord,
    dst: &mut CopyDst<'_, '_>,
    atom_remap: Option<(&AtomTable, &AtomTable)>,
) -> NifResult<RawWord> {
    if is_immediate_word(root) {
        return remap_immediate_word(root, atom_remap);
    }
    let mut memo: HashMap<(u8, usize), RawWord> = HashMap::new();
    let mut work = vec![CopyWork::Visit(root)];
    let mut results: Vec<RawWord> = Vec::new();

    while let Some(item) = work.pop() {
        match item {
            CopyWork::Visit(w) => {
                if is_immediate_word(w) {
                    results.push(remap_immediate_word(w, atom_remap)?);
                    continue;
                }
                let key = src_node_key(w);
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                    continue;
                }
                if is_cons_word(w) {
                    let pair = src
                        .object_tail(w, TAG_CONS)
                        .and_then(|s| s.get(..2))
                        .ok_or(NifError::BadArg)?;
                    work.push(CopyWork::BuildCons(key));
                    work.push(CopyWork::Visit(pair[1]));
                    work.push(CopyWork::Visit(pair[0]));
                    continue;
                }
                let ptr_tag = if is_tuple_word(w) {
                    TAG_TUPLE
                } else {
                    TAG_BOXED
                };
                let tail = src.object_tail(w, ptr_tag).ok_or(NifError::BadArg)?;
                let hdr = tail.first().ok_or(NifError::BadArg)?.0;
                let subtag = hdr & HDR_SUBTAG_MASK;
                if subtag == HDR_REFC_BIN {
                    let byte_len = RawWord::header_payload(hdr);
                    let bin_id = tail.get(1).ok_or(NifError::BadArg)?.0 as u32;
                    let shared = src
                        .clone_shared_bin(bin_id, byte_len)
                        .ok_or(NifError::BadArg)?;
                    let out = dst.alloc_refc(byte_len, shared);
                    memo.insert(key, out);
                    results.push(out);
                    continue;
                }
                if atom_remap.is_some() && (subtag == HDR_FLATMAP || subtag == HDR_HAMT_NODE) {
                    let pairs = collect_map_pairs_iter(&src, w).ok_or(NifError::BadArg)?;
                    work.push(CopyWork::BuildRemappedMap {
                        key,
                        is_hamt: subtag == HDR_HAMT_NODE,
                        pair_count: pairs.len(),
                    });
                    for &(k, v) in pairs.iter().rev() {
                        work.push(CopyWork::Visit(v));
                        work.push(CopyWork::Visit(k));
                    }
                    continue;
                }
                let layout = decode_header_layout(hdr).ok_or(NifError::BadArg)?;
                let obj_words = tail.get(..layout.total_words).ok_or(NifError::BadArg)?;
                if subtag == HDR_COLD_HANDLE
                    && let Some(slot_w) = obj_words.get(1)
                {
                    let gen_id = RawWord::header_payload(hdr) as u32;
                    let slot_idx = slot_w.0 as u32;
                    src.each_cold_carrier(w, slot_idx, gen_id, &mut |cold| dst.retain_cold(cold));
                    if let Some(keep) = src.kept_handle(slot_idx, gen_id) {
                        dst.retain_kept(slot_idx, gen_id, keep);
                    }
                }
                if layout.traced_start == layout.traced_end {
                    let out = if let Some((src_atoms, dst_atoms)) = atom_remap
                        && (subtag == HDR_CLOSURE || subtag == HDR_NATIVE_REC)
                    {
                        let mut words_vec = obj_words.to_vec();
                        remap_packed_header_words(hdr, &mut words_vec, src_atoms, dst_atoms)?;
                        dst.alloc_words(ptr_tag, &words_vec, 0..0)
                    } else {
                        dst.alloc_words(ptr_tag, obj_words, 0..0)
                    };
                    memo.insert(key, out);
                    results.push(out);
                } else {
                    let mut words_vec = obj_words.to_vec();
                    if subtag == HDR_MATCH_CTX
                        && let Some(cursor) = src.queued_match_cursor(w)
                        && let Some(slot) = words_vec.get_mut(2)
                    {
                        *slot = cursor;
                    }
                    if let Some((src_atoms, dst_atoms)) = atom_remap {
                        remap_packed_header_words(hdr, &mut words_vec, src_atoms, dst_atoms)?;
                    }
                    let child_slice = obj_words
                        .get(layout.traced_start..layout.traced_end)
                        .ok_or(NifError::BadArg)?;
                    work.push(CopyWork::BuildCompound {
                        ptr_tag,
                        key,
                        words: words_vec,
                        traced_start: layout.traced_start,
                        traced_end: layout.traced_end,
                    });
                    for &child in child_slice.iter().rev() {
                        work.push(CopyWork::Visit(child));
                    }
                }
            }
            CopyWork::BuildCons(key) => {
                let tail = results.pop().ok_or(NifError::BadArg)?;
                let head = results.pop().ok_or(NifError::BadArg)?;
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                } else {
                    let out = dst.alloc_cons(head, tail);
                    memo.insert(key, out);
                    results.push(out);
                }
            }
            CopyWork::BuildCompound {
                ptr_tag,
                key,
                mut words,
                traced_start,
                traced_end,
            } => {
                let count = traced_end.saturating_sub(traced_start);
                if results.len() < count {
                    return Err(NifError::BadArg);
                }
                for idx in (traced_start..traced_end).rev() {
                    let child = results.pop().ok_or(NifError::BadArg)?;
                    if let Some(slot) = words.get_mut(idx) {
                        *slot = child;
                    }
                }
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                } else {
                    let out = dst.alloc_words(ptr_tag, &words, traced_start..traced_end);
                    memo.insert(key, out);
                    results.push(out);
                }
            }
            CopyWork::BuildRemappedMap {
                key,
                is_hamt,
                pair_count,
            } => {
                if results.len() < pair_count.saturating_mul(2) {
                    return Err(NifError::BadArg);
                }
                let mut pairs = Vec::with_capacity(pair_count);
                for _ in 0..pair_count {
                    let v = results.pop().ok_or(NifError::BadArg)?;
                    let k = results.pop().ok_or(NifError::BadArg)?;
                    pairs.push((k, v));
                }
                if let Some(&cached) = memo.get(&key) {
                    results.push(cached);
                } else {
                    let Some((_, dst_atoms)) = atom_remap else {
                        return Err(NifError::BadArg);
                    };
                    let CopyDst::Heap { heap, .. } = dst else {
                        return Err(NifError::BadArg);
                    };
                    let out = if is_hamt || pairs.len() > MAX_FLATMAP_ARITY {
                        alloc_hamt_from_pairs(heap, Some(dst_atoms), &pairs)
                    } else {
                        alloc_flatmap_pairs_with_atoms_raw(heap, Some(dst_atoms), &pairs)
                            .map_err(NifError::from_heap_err)?
                    };
                    memo.insert(key, out);
                    results.push(out);
                }
            }
        }
    }
    results.pop().ok_or(NifError::BadArg)
}

// ============================================================================
// `NifAtom`, `Encoder`, & `Decoder<'a>` Surface
// ============================================================================

/// Zero-cost interned BEAM atom handle tagged with its owning `AtomTable::table_id()`.
///
/// Invariant: `table_id == 0` iff `id <= BOOTSTRAP_ATOMS.len()`. Bootstrap atoms
/// (`1..=BOOTSTRAP_ATOMS.len()`) are table-independent; dynamic atoms interned
/// through an [`Env`] or wrapped via [`Self::from_table`] carry that table's id,
/// so [`Self::to_term`] rejects cross-table reuse instead of aliasing an unrelated
/// atom in the destination table.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NifAtom {
    id: u32,
    table_id: u64,
}

impl NifAtom {
    #[inline(always)]
    const fn for_table(id: u32, table_id: u64) -> Self {
        let owner = if id <= BOOTSTRAP_ATOMS.len() as u32 {
            0
        } else {
            table_id
        };
        Self {
            id,
            table_id: owner,
        }
    }

    /// Wraps a bootstrap atom index (`1..=BOOTSTRAP_ATOMS.len()`).
    ///
    /// For dynamic atoms owned by an [`AtomTable`], use [`Self::from_table`] or
    /// [`Env::intern_atom`].
    #[inline(always)]
    pub const fn from_raw_id(id: u32) -> Self {
        debug_assert!(
            id as usize <= BOOTSTRAP_ATOMS.len(),
            "NifAtom::from_raw_id only accepts bootstrap atom IDs; use NifAtom::from_table for dynamic atoms"
        );
        Self { id, table_id: 0 }
    }

    /// Wraps an atom index belonging to `atoms`, tagging dynamic atoms with
    /// `atoms.table_id()` and bootstrap atoms with `table_id == 0`.
    #[inline(always)]
    pub fn from_table(atoms: &AtomTable, id: u32) -> Self {
        Self::for_table(id, atoms.table_id())
    }

    #[inline(always)]
    pub const fn as_u32(self) -> u32 {
        self.id
    }

    #[inline(always)]
    pub const fn to_raw(self) -> RawWord {
        RawWord::atom(self.id)
    }

    #[inline(always)]
    pub const fn ok() -> Self {
        Self::from_raw_id(ATOM_OK)
    }

    #[inline(always)]
    pub const fn error() -> Self {
        Self::from_raw_id(ATOM_ERROR)
    }

    #[inline(always)]
    pub const fn true_() -> Self {
        Self::from_raw_id(ATOM_TRUE)
    }

    #[inline(always)]
    pub const fn false_() -> Self {
        Self::from_raw_id(ATOM_FALSE)
    }

    #[inline(always)]
    pub const fn undefined() -> Self {
        Self::from_raw_id(ATOM_UNDEFINED)
    }

    #[inline(always)]
    pub const fn badarg() -> Self {
        Self::from_raw_id(ATOM_BADARG)
    }

    #[inline]
    pub fn from_str(env: Env<'_>, name: &str) -> NifResult<Self> {
        env.intern_atom(name)
    }

    #[inline]
    pub fn from_term(term: NifTerm<'_>) -> NifResult<Self> {
        let id = term.raw.as_atom().ok_or(NifError::BadArg)?;
        let table_id = term.env.0.state.borrow().atoms.table_id();
        Ok(Self::for_table(id, table_id))
    }

    #[inline]
    pub fn to_term<'a>(self, env: Env<'a>) -> NifTerm<'a> {
        if self.table_id != 0 {
            let dst_table_id = env.0.state.borrow().atoms.table_id();
            if self.table_id != dst_table_id {
                return env.make_badarg_term();
            }
        }
        NifTerm {
            env,
            raw: RawWord::atom(self.id),
        }
    }
}

/// Rustler `0.37.4` value encoding trait targeting `Env<'a>` directly.
pub trait Encoder {
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a>;
}

/// Rustler `0.37.4` call-scoped value decoding trait.
pub trait Decoder<'a>: Sized + 'a {
    fn decode(term: NifTerm<'a>) -> NifResult<Self>;
}

impl Encoder for NifTerm<'_> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.in_env(env)
    }
}

impl<'a> Decoder<'a> for NifTerm<'a> {
    #[inline(always)]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        Ok(term)
    }
}

impl<T: Encoder + ?Sized> Encoder for &T {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        <T as Encoder>::encode(self, env)
    }
}

impl<T: Encoder + ?Sized> Encoder for Box<T> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.as_ref().encode(env)
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Box<T> {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        T::decode(term).map(Box::new)
    }
}

impl Encoder for () {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        NifTerm {
            env,
            raw: RawWord::EMPTY_TUPLE,
        }
    }
}

impl<'a> Decoder<'a> for () {
    #[inline(always)]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        if term.raw.0 == EMPTY_TUPLE_RAW {
            Ok(())
        } else {
            Err(NifError::BadArg)
        }
    }
}

impl Encoder for bool {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        NifTerm {
            env,
            raw: RawWord::atom(if *self { ATOM_TRUE } else { ATOM_FALSE }),
        }
    }
}

impl<'a> Decoder<'a> for bool {
    #[inline(always)]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        match term.raw.as_atom() {
            Some(ATOM_TRUE) => Ok(true),
            Some(ATOM_FALSE) => Ok(false),
            _ => Err(NifError::BadArg),
        }
    }
}

impl Encoder for NifAtom {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.to_term(env)
    }
}

impl<'a> Decoder<'a> for NifAtom {
    #[inline(always)]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        Self::from_term(term)
    }
}

#[inline]
fn to_u64_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<u64> {
    if let Some(s) = raw.as_small() {
        return u64::try_from(s).ok();
    }
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    if RawWord::big_int_is_negative(hdr) || RawWord::header_payload(hdr) != 1 {
        return None;
    }
    tail.get(1).map(|w| w.0)
}

#[inline]
fn to_u128_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<u128> {
    if let Some(s) = raw.as_small() {
        return u128::try_from(s).ok();
    }
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let len = RawWord::header_payload(hdr);
    if RawWord::big_int_is_negative(hdr) || len == 0 || len > 2 {
        return None;
    }
    let lo = tail.get(1)?.0 as u128;
    let hi = if len == 2 {
        (tail.get(2)?.0 as u128) << 64
    } else {
        0
    };
    Some(lo | hi)
}

macro_rules! impl_signed_int_codec {
    ($ty:ty) => {
        impl Encoder for $ty {
            #[inline(always)]
            fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
                let raw = from_i64(&mut env.0.state.borrow_mut().heap, *self as i64);
                NifTerm { env, raw }
            }
        }

        impl<'a> Decoder<'a> for $ty {
            #[inline]
            fn decode(term: NifTerm<'a>) -> NifResult<Self> {
                if let Some(s) = term.raw.as_small() {
                    return <$ty>::try_from(s).map_err(|_| NifError::BadArg);
                }
                let st = term.env.0.state.borrow();
                let v = to_i64_in_heap(&st.heap, term.raw).ok_or(NifError::BadArg)?;
                <$ty>::try_from(v).map_err(|_| NifError::BadArg)
            }
        }
    };
}

impl_signed_int_codec!(i8);
impl_signed_int_codec!(i16);
impl_signed_int_codec!(i32);
impl_signed_int_codec!(i64);
impl_signed_int_codec!(isize);

macro_rules! impl_unsigned_int_codec {
    ($ty:ty) => {
        impl Encoder for $ty {
            #[inline(always)]
            fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
                let raw = from_u64(&mut env.0.state.borrow_mut().heap, *self as u64);
                NifTerm { env, raw }
            }
        }

        impl<'a> Decoder<'a> for $ty {
            #[inline]
            fn decode(term: NifTerm<'a>) -> NifResult<Self> {
                if let Some(s) = term.raw.as_small() {
                    return <$ty>::try_from(s).map_err(|_| NifError::BadArg);
                }
                let st = term.env.0.state.borrow();
                let v = to_u64_in_heap(&st.heap, term.raw).ok_or(NifError::BadArg)?;
                <$ty>::try_from(v).map_err(|_| NifError::BadArg)
            }
        }
    };
}

impl_unsigned_int_codec!(u8);
impl_unsigned_int_codec!(u16);
impl_unsigned_int_codec!(u32);
impl_unsigned_int_codec!(u64);
impl_unsigned_int_codec!(usize);

impl Encoder for i128 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let raw = from_i128(&mut env.0.state.borrow_mut().heap, *self);
        NifTerm { env, raw }
    }
}

impl<'a> Decoder<'a> for i128 {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return Ok(s as i128);
        }
        let st = term.env.0.state.borrow();
        to_i128_in_heap(&st.heap, term.raw).ok_or(NifError::BadArg)
    }
}

impl Encoder for u128 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let raw = from_u128(&mut env.0.state.borrow_mut().heap, *self);
        NifTerm { env, raw }
    }
}

impl<'a> Decoder<'a> for u128 {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return u128::try_from(s).map_err(|_| NifError::BadArg);
        }
        let st = term.env.0.state.borrow();
        to_u128_in_heap(&st.heap, term.raw).ok_or(NifError::BadArg)
    }
}

impl Encoder for f64 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        if self.is_finite() {
            let raw = env.0.state.borrow_mut().heap.alloc_float(*self);
            NifTerm { env, raw }
        } else {
            env.make_badarg_term()
        }
    }
}

impl<'a> Decoder<'a> for f64 {
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        if let Some(s) = term.raw.as_small() {
            return Ok(s as f64);
        }
        let st = term.env.0.state.borrow();
        let tail = st
            .heap
            .object_tail(term.raw, TAG_BOXED)
            .ok_or(NifError::BadArg)?;
        let &hdr = tail.first().ok_or(NifError::BadArg)?;
        match hdr.0 & HDR_SUBTAG_MASK {
            HDR_FLOAT => {
                let bits = tail.get(1).ok_or(NifError::BadArg)?.0;
                let v = f64::from_bits(bits);
                if v.is_finite() {
                    Ok(v)
                } else {
                    Err(NifError::BadArg)
                }
            }
            HDR_BIG_INT => to_i64_in_heap(&st.heap, term.raw)
                .map(|v| v as f64)
                .ok_or(NifError::BadArg),
            _ => Err(NifError::BadArg),
        }
    }
}

impl Encoder for f32 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        f64::from(*self).encode(env)
    }
}

impl<'a> Decoder<'a> for f32 {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let v = f64::decode(term)? as f32;
        if v.is_finite() {
            Ok(v)
        } else {
            Err(NifError::BadArg)
        }
    }
}

impl Encoder for str {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let raw = alloc_binary_raw(&mut env.0.state.borrow_mut().heap, self.as_bytes());
        NifTerm { env, raw }
    }
}

impl Encoder for String {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.as_str().encode(env)
    }
}

impl<'a> Decoder<'a> for &'a str {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let bin = NifBinary::from_term(term)?;
        core::str::from_utf8(bin.as_slice()).map_err(|_| NifError::BadArg)
    }
}

impl<'a> Decoder<'a> for String {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        <&str>::decode(term).map(ToOwned::to_owned)
    }
}

impl<'a> Decoder<'a> for &'a [u8] {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        NifBinary::from_term(term).map(|b| b.as_slice())
    }
}

impl Encoder for NifBinary<'_> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.to_term(env)
    }
}

impl<'a> Decoder<'a> for NifBinary<'a> {
    #[inline(always)]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        NifBinary::from_term(term)
    }
}

impl Encoder for NifBitstring<'_> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.to_term(env)
    }
}

impl<'a> Decoder<'a> for NifBitstring<'a> {
    #[inline(always)]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        NifBitstring::from_term(term)
    }
}

impl<T: Encoder> Encoder for [T] {
    /// Iteratively encodes slice into a BEAM proper list (`0` stack recursion for 5,000+ elems!).
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let mut encoded = Vec::with_capacity(self.len());
        for item in self {
            encoded.push(item.encode(env).raw);
        }
        let mut st = env.0.state.borrow_mut();
        let mut acc = RawWord::nil();
        for w in encoded.into_iter().rev() {
            acc = st.heap.alloc_cons(w, acc);
        }
        NifTerm { env, raw: acc }
    }
}

impl<T: Encoder> Encoder for Vec<T> {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.as_slice().encode(env)
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Vec<T> {
    /// Iteratively decodes a proper BEAM list (`0` stack recursion, explicit `MAX_NIF_CONTAINER_LEN` cap).
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let mut iter = term.into_list_iterator()?;
        let mut out = Vec::new();
        while let Some(elem) = iter.next_checked()? {
            if out.len() >= MAX_NIF_CONTAINER_LEN {
                return Err(NifError::RaiseAtom("system_limit"));
            }
            out.push(T::decode(elem)?);
        }
        Ok(out)
    }
}

macro_rules! impl_nif_tuple {
    ($len:literal; $($ty:ident $idx:tt),+) => {
        impl<$($ty: Encoder),+> Encoder for ($($ty,)+) {
            fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
                let words = [$(self.$idx.encode(env).raw),+];
                let raw = env.0.state.borrow_mut().heap.alloc_tuple(&words);
                NifTerm { env, raw }
            }
        }

        impl<'a, $($ty: Decoder<'a>),+> Decoder<'a> for ($($ty,)+) {
            fn decode(term: NifTerm<'a>) -> NifResult<Self> {
                let elems: [RawWord; $len] = {
                    let st = term.env.0.state.borrow();
                    let tail = st.heap.object_tail(term.raw, TAG_TUPLE).ok_or(NifError::BadArg)?;
                    let &hdr = tail.first().ok_or(NifError::BadArg)?;
                    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                        || RawWord::header_payload(hdr.0) != $len
                    {
                        return Err(NifError::BadArg);
                    }
                    let slice = tail.get(1..1 + $len).ok_or(NifError::BadArg)?;
                    let mut buf = [RawWord::nil(); $len];
                    for (d, s) in buf.iter_mut().zip(slice.iter()) {
                        *d = *s;
                    }
                    buf
                };
                Ok(($($ty::decode(NifTerm { env: term.env, raw: elems[$idx] })?,)+))
            }
        }
    };
}

impl_nif_tuple!(1; A 0);
impl_nif_tuple!(2; A 0, B 1);
impl_nif_tuple!(3; A 0, B 1, C 2);
impl_nif_tuple!(4; A 0, B 1, C 2, D 3);
impl_nif_tuple!(5; A 0, B 1, C 2, D 3, E 4);
impl_nif_tuple!(6; A 0, B 1, C 2, D 3, E 4, F 5);

impl<T: Encoder> Encoder for Option<T> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        match self {
            Some(v) => v.encode(env),
            None => env
                .intern_atom("nil")
                .unwrap_or(NifAtom::undefined())
                .to_term(env),
        }
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Option<T> {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        if let Ok(v) = T::decode(term) {
            return Ok(Some(v));
        }
        if let Ok(atom_str) = term.atom_to_string()
            && atom_str == "nil"
        {
            return Ok(None);
        }
        Err(NifError::BadArg)
    }
}

impl<T: Encoder> Encoder for ErlOption<T> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        match &self.0 {
            Some(v) => v.encode(env),
            None => NifAtom::undefined().to_term(env),
        }
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for ErlOption<T> {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        if let Ok(v) = T::decode(term) {
            return Ok(ErlOption(Some(v)));
        }
        if term.raw.as_atom() == Some(ATOM_UNDEFINED) {
            return Ok(ErlOption(None));
        }
        Err(NifError::BadArg)
    }
}

impl<T: Encoder, E: Encoder> Encoder for Result<T, E> {
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let (tag, payload) = match self {
            Ok(v) => (RawWord::atom(ATOM_OK), v.encode(env).raw),
            Err(e) => (RawWord::atom(ATOM_ERROR), e.encode(env).raw),
        };
        let raw = env.0.state.borrow_mut().heap.alloc_tuple2(tag, payload);
        NifTerm { env, raw }
    }
}

impl<'a, T: Decoder<'a>, E: Decoder<'a>> Decoder<'a> for Result<T, E> {
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let (tag, payload): (NifAtom, NifTerm<'a>) = term.decode()?;
        match tag.as_u32() {
            ATOM_OK => Ok(Ok(payload.decode()?)),
            ATOM_ERROR => Ok(Err(payload.decode()?)),
            _ => Err(NifError::BadArg),
        }
    }
}

impl<K, V, S> Encoder for HashMap<K, V, S>
where
    K: Encoder + Eq + Hash,
    V: Encoder,
    S: core::hash::BuildHasher,
{
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let mut encoded = Vec::with_capacity(self.len());
        for (k, v) in self {
            encoded.push((k.encode(env).raw, v.encode(env).raw));
        }
        let mut st = env.0.state.borrow_mut();
        // A stable sort brings `=:=` encodings together in iteration order; the last wins.
        encoded.sort_by(|(a, _), (b, _)| beam_cmp_in_heap(&st.heap, Some(st.atoms), *a, *b, true));
        let mut unique_pairs: Vec<(RawWord, RawWord)> = Vec::with_capacity(encoded.len());
        for (k, v) in encoded {
            match unique_pairs.last_mut() {
                Some((last, existing_v))
                    if beam_eq_exact_in_heap(&st.heap, Some(st.atoms), *last, k) =>
                {
                    *existing_v = v;
                }
                _ => unique_pairs.push((k, v)),
            }
        }
        match build_map_from_unique_pairs(&mut st, unique_pairs) {
            Ok(raw) => NifTerm { env, raw },
            Err(_) => {
                drop(st);
                env.make_badarg_term()
            }
        }
    }
}

impl<'a, K, V, S> Decoder<'a> for HashMap<K, V, S>
where
    K: Decoder<'a> + Eq + Hash,
    V: Decoder<'a>,
    S: core::hash::BuildHasher + Default + 'a,
{
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let size = term.map_size()?;
        if size > MAX_NIF_CONTAINER_LEN {
            return Err(NifError::RaiseAtom("system_limit"));
        }
        let iter = MapIterator::new(term).ok_or(NifError::BadArg)?;
        let mut out = HashMap::with_capacity_and_hasher(size, S::default());
        for (k, v) in iter {
            out.insert(K::decode(k)?, V::decode(v)?);
        }
        Ok(out)
    }
}

/// Writes the handle of `res` (slot `id`) into `heap`, which takes custody when `res` carries it.
fn write_resource_handle<T: Any + Send + Sync + 'static>(
    heap: &mut HeapMut<'_>,
    id: ColdHandleId,
    res: &ResourceArc<T>,
) -> RawWord {
    match res.cold_ref() {
        Some(cold) => alloc_cold_handle_in_heap(heap, cold),
        None => alloc_untracked_cold_handle_in_heap(heap, id),
    }
}

impl<T: Any + Send + Sync + 'static> Encoder for ResourceArc<T> {
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        let mut st = env.0.state.borrow_mut();
        // A shared-table slot keeps its identity while it is alive; one that already retired
        // gets a fresh slot below.
        let cold = self
            .cold_ref()
            .cloned()
            .or_else(|| match (&st.resources, self.handle()) {
                (ResourceTableRef::Shared(tbl), Some(id)) => tbl.custody(id),
                _ => None,
            });
        if let Some(cold) = cold {
            st.retain_resource_arc(cold.id(), self);
            let raw = alloc_cold_handle_in_heap(&mut st.heap, &cold);
            return NifTerm { env, raw };
        }
        if let Some(id) = self.handle()
            && !matches!(st.resources, ResourceTableRef::Shared(_))
        {
            st.retain_resource_arc(id, self);
            let raw = alloc_untracked_cold_handle_in_heap(&mut st.heap, id);
            return NifTerm { env, raw };
        }
        if let Some((id, registered)) = st
            .resources
            .alloc_resource_arc(Arc::clone(self.as_arc()), None)
        {
            st.retain_resource_arc(id, &registered);
            let raw = write_resource_handle(&mut st.heap, id, &registered);
            return NifTerm { env, raw };
        }
        drop(st);
        env.make_badarg_term()
    }
}

impl<'a, T: Any + Send + Sync + 'static> Decoder<'a> for ResourceArc<T> {
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let mut st = term.env.0.state.borrow_mut();
        // A resource binary decodes to the resource its bytes belong to.
        let id = read_cold_handle_in_heap(&st.heap, term.raw)
            .or_else(|| binary_resource_in_heap(&st.heap, term.raw))
            .ok_or(NifError::BadArg)?;
        if id.kind != ColdKind::Resource {
            return Err(NifError::BadArg);
        }
        if let Some(arc) = st
            .resources
            .get_resource_arc::<T>(id.slot_idx, id.generation)
        {
            st.retain_resource_arc(id, &arc);
            return Ok(arc);
        }
        if let Some(arc) = st.lookup_kept_resource_arc::<T>(id) {
            return Ok(arc);
        }
        Err(NifError::BadArg)
    }
}

impl Encoder for Truthy {
    #[inline(always)]
    fn encode<'a>(&self, env: Env<'a>) -> NifTerm<'a> {
        self.0.encode(env)
    }
}

impl<'a> Decoder<'a> for Truthy {
    #[inline]
    fn decode(term: NifTerm<'a>) -> NifResult<Self> {
        let is_falsey = term.raw.as_atom().is_some_and(|id| {
            let st = term.env.0.state.borrow();
            st.atoms
                .with_str(id, |name| matches!(name, "false" | "nil"))
                == Some(true)
        });
        Ok(Self(!is_falsey))
    }
}

// ============================================================================
// `invoke_rustler_nif` -> `0x7D` `rax` `BifRet<'call>` Bridge & ASM Probe
// ============================================================================

#[inline]
const fn map_raise_atom_err(name: &str) -> BifErr {
    match name.as_bytes() {
        b"badarg" => BifErr::BadArg,
        b"badarity" => BifErr::BadArity,
        b"badmap" => BifErr::BadMap,
        b"badkey" => BifErr::BadKey,
        b"system_limit" => BifErr::SystemLimit,
        _ => BifErr::BadArg,
    }
}

/// Adapts a synchronous Rustler NIF function `fn(Env<'a>, &[NifTerm<'a>]) -> NifResult<NifTerm<'a>>`
/// directly onto `BifCtx<'call>` returning single-register `BifRet<'call>` in `rax` (`0` `sret` spills!).
#[inline(always)]
pub fn invoke_rustler_nif<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    args: &[BifVal<'call>],
    nif_fn: for<'a> fn(Env<'a>, &[NifTerm<'a>]) -> NifResult<NifTerm<'a>>,
) -> BifRet<'call> {
    invoke_rustler_nif_inner(ctx, atoms, resources, None, args, None, nif_fn)
}

/// Extended adapter also recording custom `RaiseAtom`/`RaiseTerm`/`nif_panicked` exception payloads.
pub fn invoke_rustler_nif_with_exception<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    self_pid: Option<RawWord>,
    args: &[BifVal<'call>],
    raised_out: &mut Option<RawWord>,
    nif_fn: for<'a> fn(Env<'a>, &[NifTerm<'a>]) -> NifResult<NifTerm<'a>>,
) -> BifRet<'call> {
    *raised_out = None;
    invoke_rustler_nif_inner(
        ctx,
        atoms,
        resources,
        self_pid,
        args,
        Some(raised_out),
        nif_fn,
    )
}

#[inline(always)]
fn invoke_rustler_nif_inner<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    resources: ResourceTableRef<'_>,
    self_pid: Option<RawWord>,
    args: &[BifVal<'call>],
    raised_out: Option<&mut Option<RawWord>>,
    nif_fn: for<'a> fn(Env<'a>, &[NifTerm<'a>]) -> NifResult<NifTerm<'a>>,
) -> BifRet<'call> {
    with_nif_env(ctx, atoms, resources, self_pid, |env| {
        let res = catch_unwind(AssertUnwindSafe(|| {
            let call_res = if args.len() <= 8 {
                let mut stack_terms = [NifTerm {
                    env,
                    raw: RawWord::nil(),
                }; 8];
                for (dst, src) in stack_terms.iter_mut().zip(args.iter()) {
                    dst.raw = src.raw(BIF_RAW);
                }
                let arg_slice = stack_terms.get(..args.len()).unwrap_or(&[]);
                nif_fn(env, arg_slice)
            } else {
                let mut heap_terms = Vec::with_capacity(args.len());
                for src in args {
                    heap_terms.push(NifTerm {
                        env,
                        raw: src.raw(BIF_RAW),
                    });
                }
                nif_fn(env, &heap_terms)
            };
            match call_res {
                Ok(term) => {
                    if env.is_badarg_marked() {
                        (BifRet::err(BifErr::BadArg), None)
                    } else {
                        (
                            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, term.raw)),
                            None,
                        )
                    }
                }
                Err(NifError::BadArg) => (BifRet::err(BifErr::BadArg), None),
                Err(NifError::Atom(name)) => {
                    if env.is_badarg_marked() {
                        (BifRet::err(BifErr::BadArg), None)
                    } else {
                        match env.intern_atom(name) {
                            Ok(atom) => (BifRet::ok(BifVal::atom(BIF_RAW, atom.as_u32())), None),
                            Err(_) => (BifRet::err(BifErr::BadArg), None),
                        }
                    }
                }
                Err(NifError::Term(enc)) => {
                    let payload = enc.encode(env);
                    if env.is_badarg_marked() {
                        (BifRet::err(BifErr::BadArg), None)
                    } else {
                        let tup = env
                            .0
                            .state
                            .borrow_mut()
                            .heap
                            .alloc_tuple2(RawWord::atom(ATOM_ERROR), payload.raw);
                        (
                            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup)),
                            None,
                        )
                    }
                }
                Err(NifError::RaiseAtom(name)) => match env.intern_atom(name) {
                    Ok(atom) => (
                        BifRet::err(map_raise_atom_err(name)),
                        Some(RawWord::atom(atom.as_u32())),
                    ),
                    Err(_) => (
                        BifRet::err(BifErr::BadArg),
                        Some(RawWord::atom(ATOM_BADARG)),
                    ),
                },
                Err(NifError::RaiseTerm(enc)) => {
                    let payload = enc.encode(env);
                    let raised = if env.is_badarg_marked() {
                        RawWord::atom(ATOM_BADARG)
                    } else {
                        payload.raw
                    };
                    (BifRet::err(BifErr::BadArg), Some(raised))
                }
            }
        }));
        match res {
            Ok((ret, raised)) => {
                if let (Some(out), Some(val)) = (raised_out, raised) {
                    *out = Some(val);
                }
                ret
            }
            Err(_) => {
                if let Some(out) = raised_out {
                    let id = env.0.state.borrow().atoms.intern("nif_panicked");
                    *out = Some(RawWord::atom(id));
                }
                BifRet::err(BifErr::BadArg)
            }
        }
    })
}

/// Non-generic instance of the NIF bridge for `--emit=asm` inspection of its spill and
/// bounds-check code. The generated code depends on target and optimization settings, so
/// this function makes no code-generation guarantee by itself.
#[inline(never)]
pub fn nif_add_i64_probe<'call>(ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    fn add_i64<'a>(env: Env<'a>, args: &[NifTerm<'a>]) -> NifResult<NifTerm<'a>> {
        let &[a0, a1] = args else {
            return Err(NifError::BadArg);
        };
        let x = i64::decode(a0)?;
        let y = i64::decode(a1)?;
        let sum = x.checked_add(y).ok_or(NifError::BadArg)?;
        Ok(sum.encode(env))
    }
    invoke_rustler_nif(
        ctx,
        &PROBE_BOOTSTRAP_ATOMS,
        ResourceTableRef::None,
        args,
        add_i64,
    )
}

// ============================================================================
// `erly-term-hash::TermSource` Over `HeapMut` (`NifTerm::hash_phash2`)
// ============================================================================

struct NifHashSource<'a, 'h> {
    heap: &'a HeapMut<'h>,
    atoms: &'a [String],
    /// Each generation's fun entries, which a local fun's hash reads.
    funs: Option<&'a dreamvm_core_word::FunIdentityTable>,
    root: RawWord,
}

impl<'a> NifHashSource<'a, '_> {
    fn atom_bytes(&self, id: u32) -> Result<&'a [u8], HashError> {
        self.atoms
            .get(id as usize)
            .map(String::as_bytes)
            .ok_or(HashError::InvalidSource {
                detail: "unknown atom id",
            })
    }
}

impl<'a, 'h> TermSource<'a> for NifHashSource<'a, 'h> {
    type Node = RawWord;

    fn root(&'a self) -> Self::Node {
        self.root
    }

    fn view(&'a self, node: Self::Node) -> Result<TermView<'a, Self::Node>, HashError> {
        if let Some(i) = node.as_small() {
            return Ok(TermView::Integer(i));
        }
        if node.is_nil() {
            return Ok(TermView::Nil);
        }
        if node.0 == EMPTY_TUPLE_RAW {
            return Ok(TermView::Tuple { arity: 0 });
        }
        if let Some(atom_id) = node.as_atom() {
            let s = self
                .atoms
                .get(atom_id as usize)
                .ok_or(HashError::InvalidSource {
                    detail: "unknown atom id",
                })?;
            return Ok(TermView::Atom(s.as_bytes()));
        }
        if let Some((_, _, local_id)) = node.as_pid() {
            return Ok(TermView::Pid(local_id));
        }
        if let Some((local_id, _)) = node.as_port() {
            return Ok(TermView::Port(local_id as u64));
        }
        if is_cons_word(node) {
            let pair = self
                .heap
                .object_tail(node, TAG_CONS)
                .and_then(|s| s.get(..2))
                .ok_or(HashError::InvalidSource { detail: "bad cons" })?;
            return Ok(TermView::Cons {
                head: pair[0],
                tail: pair[1],
            });
        }
        if is_tuple_word(node) {
            let hdr = self
                .heap
                .object_tail(node, TAG_TUPLE)
                .and_then(|s| s.first())
                .ok_or(HashError::InvalidSource {
                    detail: "bad tuple",
                })?
                .0;
            return Ok(TermView::Tuple {
                arity: RawWord::header_payload(hdr),
            });
        }
        let s = self
            .heap
            .object_tail(node, TAG_BOXED)
            .ok_or(HashError::InvalidSource {
                detail: "bad boxed",
            })?;
        let hdr = s
            .first()
            .ok_or(HashError::InvalidSource {
                detail: "bad boxed",
            })?
            .0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_BIG_INT => {
                let len = RawWord::header_payload(hdr);
                let limbs = s.get(1..1 + len).ok_or(HashError::InvalidSource {
                    detail: "bad bigint",
                })?;
                let mut bytes = Vec::with_capacity(len * 8);
                for limb in limbs {
                    bytes.extend_from_slice(&limb.0.to_le_bytes());
                }
                while bytes.last() == Some(&0) {
                    bytes.pop();
                }
                Ok(TermView::BigInteger(BigInteger {
                    negative: RawWord::big_int_is_negative(hdr),
                    magnitude_le: Cow::Owned(bytes),
                }))
            }
            HDR_FLOAT => {
                let bits = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad float",
                    })?
                    .0;
                Ok(TermView::Float(f64::from_bits(bits)))
            }
            HDR_LOCAL_REF | HDR_COLD_HANDLE => {
                let word1 = s
                    .get(1)
                    .ok_or(HashError::InvalidSource { detail: "bad ref" })?
                    .0;
                let [first, _, _] = local_ref_wire_numbers(hdr, word1);
                Ok(TermView::Reference(first))
            }
            HDR_EXTERNAL_ID => {
                let id = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad ext id",
                    })?
                    .0;
                match (hdr >> 7) & 0b11 {
                    0 => Ok(TermView::Pid(id as u32)),
                    1 => Ok(TermView::Port(id)),
                    2 => Ok(TermView::Reference(id as u32)),
                    _ => Err(HashError::UnsupportedTerm { kind: "ext_id" }),
                }
            }
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let pairs = collect_map_pairs_in_heap(self.heap, node)
                    .map_err(|_| HashError::InvalidSource { detail: "bad map" })?;
                Ok(TermView::Map { size: pairs.len() })
            }
            HDR_HEAP_BIN => {
                let len = RawWord::header_payload(hdr);
                let words = s
                    .get(1..1 + len.div_ceil(8))
                    .ok_or(HashError::InvalidSource {
                        detail: "bad heapbin",
                    })?;
                let bytes = unpack_heap_bin_words(words, 0, len, Global).ok_or(
                    HashError::InvalidSource {
                        detail: "bad heapbin",
                    },
                )?;
                Ok(TermView::BitString(HashBitString {
                    bytes: Cow::Owned(bytes),
                    bit_len: len * 8,
                }))
            }
            HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad refcbin",
                    })?
                    .0 as u32;
                let slice =
                    self.heap
                        .bins
                        .get_slice(bin_id, len)
                        .ok_or(HashError::InvalidSource {
                            detail: "bad refcbin",
                        })?;
                Ok(TermView::Binary(slice))
            }
            HDR_SUB_BIN => {
                let (bytes, bit_len) =
                    read_bitstring(self.heap, node).ok_or(HashError::InvalidSource {
                        detail: "bad subbin",
                    })?;
                Ok(TermView::BitString(HashBitString { bytes, bit_len }))
            }
            HDR_CLOSURE => {
                let flags = ((hdr >> 7) & 0xFF) as u8;
                let packed = s.get(1).map(|w| w.0).unwrap_or(0);
                if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                    let m_id = (packed >> 32) as usize;
                    let f_id = (packed as u32) as usize;
                    let arity = s.get(2).and_then(|w| w.as_small()).unwrap_or(0) as u32;
                    let m = self.atoms.get(m_id).map(|s| s.as_bytes()).unwrap_or(b"");
                    let f = self.atoms.get(f_id).map(|s| s.as_bytes()).unwrap_or(b"");
                    Ok(TermView::ExternalFun {
                        module: m,
                        function: f,
                        arity,
                    })
                } else {
                    // `make_hash2` hashes a local fun's entry (`erl_term_hashing.c`).
                    let entry = dreamvm_core_word::local_fun_entry(s, self.funs).ok_or(
                        HashError::InvalidSource {
                            detail: "unknown fun entry",
                        },
                    )?;
                    let module = self
                        .atoms
                        .get(entry.module_atom as usize)
                        .map(|name| name.as_bytes())
                        .ok_or(HashError::InvalidSource {
                            detail: "unknown atom id",
                        })?;
                    Ok(TermView::LocalFun {
                        module,
                        index: entry.index as u32,
                        old_uniq: entry.old_uniq.unwrap_or(0) as u32,
                        env_len: entry.env_len,
                    })
                }
            }
            HDR_NATIVE_REC => {
                let packed = s
                    .get(1)
                    .ok_or(HashError::InvalidSource {
                        detail: "bad native record",
                    })?
                    .0;
                Ok(TermView::NativeRecord {
                    module: self.atom_bytes((packed >> 32) as u32)?,
                    name: self.atom_bytes(packed as u32)?,
                    exported: RawWord::native_rec_is_exported(hdr),
                    field_count: RawWord::header_payload(hdr),
                    value_order: RecordValueOrder::AtomTableIndex,
                })
            }
            _ => Err(HashError::UnsupportedTerm { kind: "internal" }),
        }
    }

    /// Field `index` of a native record: its name from the key tuple at word 2, its
    /// value after that, as the VM's own portable hash reads them.
    fn record_field(
        &'a self,
        node: Self::Node,
        index: usize,
    ) -> Option<RecordField<'a, Self::Node>> {
        let record = self.heap.object_tail(node, TAG_BOXED)?;
        let value = *record.get(3 + index)?;
        let atom_id = self.tuple_element(*record.get(2)?, index)?.as_atom()?;
        Some(RecordField {
            name: self.atom_bytes(atom_id).ok()?,
            atom_table_index: Some(atom_id),
            value,
        })
    }

    fn tuple_element(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let tail = self.heap.object_tail(node, TAG_TUPLE)?;
        let &hdr = tail.first()?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        if index >= RawWord::header_payload(hdr.0) {
            return None;
        }
        tail.get(1 + index).copied()
    }

    fn for_each_map_pair<F>(
        &'a self,
        node: Self::Node,
        _size: usize,
        mut visit: F,
    ) -> Result<(), HashError>
    where
        F: FnMut(Self::Node, Self::Node),
    {
        let pairs = collect_map_pairs_in_heap(self.heap, node)
            .map_err(|_| HashError::InvalidSource { detail: "bad map" })?;
        for (k, v) in pairs.into_iter().rev() {
            visit(k, v);
        }
        Ok(())
    }

    fn fun_environment(&'a self, node: Self::Node, index: usize) -> Option<Self::Node> {
        let tail = self.heap.object_tail(node, TAG_BOXED)?;
        let entry = dreamvm_core_word::local_fun_entry(tail, self.funs)?;
        tail.get(entry.env_start + index).copied()
    }
}

// ============================================================================
// Link-Time Rustler VM Lifecycle Seam (`CoreVm` <-> `rustler` Without Upward Deps)
// ============================================================================

/// Registered-name lookup callback supplied by `CoreVm` to the Rustler runtime adapter.
#[doc(hidden)]
pub type WhereisLookupFn = Arc<dyn Fn(&str) -> Option<RawWord> + Send + Sync>;

/// Whether `m:f/arity` (atom indices) names an active export entry of a VM.
pub type ActiveExportFn = Arc<dyn Fn(u32, u32, u32) -> bool + Send + Sync>;

/// Finds or makes a VM's export entry for `m:f/arity` (atom indices).
pub type MakeExportStubFn = dreamvm_core_heap::etf_wire::SharedExportStubMaker;

/// Process-liveness, name-resolution, and detached-slab delivery callbacks supplied
/// by `CoreVm` to a linked `rustler` compatibility runtime.
#[doc(hidden)]
pub struct CoreVmRustlerCallbacks {
    pub atoms: Arc<AtomTable>,
    pub resources: SharedColdResourceTable,
    pub is_alive: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
    pub whereis: WhereisLookupFn,
    pub send_slab: Arc<dyn Fn(RawWord, DetachedTermSlab) -> bool + Send + Sync>,
    /// Wakes a process parked on its dirty NIF job; `false` when it is gone.
    pub dirty_done: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
    /// Whether `m:f/arity` (atom indices) is an active export entry of loaded code, a
    /// BIF, or an activated stub, as safe term decoding requires (`erts_active_export_entry`).
    pub active_export: ActiveExportFn,
    /// Stages an export stub for `m:f/arity`, as a trusted decode does
    /// (`erts_export_get_or_make_stub`).
    pub make_export_stub: MakeExportStubFn,
    /// Finds the defining module's metadata for a local fun a NIF serializes.
    /// `None` without a code server, where such a fun cannot be serialized.
    pub local_funs: Option<dreamvm_core_heap::etf_wire::SharedLocalFunResolver>,
    pub local_node: Arc<dyn Fn() -> String + Send + Sync>,
    /// The table through which the VM's BIFs name remote nodes, which also
    /// records this node's own name and creation, so a NIF's term codec
    /// encodes and decodes identities, `LOCAL_EXT` included, as those BIFs do.
    pub nodes: Arc<dreamvm_core_word::NodeIdentityTable>,
    /// Whether this VM calls functions from dynamically loaded crates (`ADR 0066`).
    pub dev_reload_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Whether reloading a NIF module rebinds its library, which OTP refuses for
    /// a library without an upgrade callback. Only interactive reload allows it.
    pub allow_nif_upgrade_bypass: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Active per-VM Rustler host lease returned by [`attach_core_rustler_vm`].
#[doc(hidden)]
pub trait CoreVmRustlerLease: Send + Sync {
    /// Run `rustler::init!(module, load = ...)` if registered for `module_name`.
    ///
    /// `predecessor_has_nif` is true when the module generation being replaced
    /// already has this library loaded, which `erlang:load_nif/2` treats as an
    /// upgrade.
    fn on_module_load(
        &self,
        module_name: &str,
        caller_pid: RawWord,
        owner: &mut dreamvm_core_heap::RegionOwner,
        load_info_raw: RawWord,
        predecessor_has_nif: bool,
    ) -> Option<Result<(), RawWord>>;

    /// Notify active resource monitors that `dead_pid` exited.
    fn on_actor_exit(&self, dead_pid: RawWord);

    /// Drain up to `limit` pending resource destructors and `down` callbacks.
    fn drain_finalizers(&self, limit: usize);
}

/// Link-time registration submitted by `dreamvm-rustler-shim` when linked.
#[doc(hidden)]
pub struct CoreRustlerRuntimeAdapter {
    pub attach_vm: fn(usize, CoreVmRustlerCallbacks) -> Box<dyn CoreVmRustlerLease>,
}

inventory::collect!(CoreRustlerRuntimeAdapter);

/// Bind `callbacks` to `resources_key` if a `rustler` runtime adapter is linked.
#[doc(hidden)]
#[must_use]
pub fn attach_core_rustler_vm(
    resources_key: usize,
    callbacks: CoreVmRustlerCallbacks,
) -> Option<Box<dyn CoreVmRustlerLease>> {
    inventory::iter::<CoreRustlerRuntimeAdapter>
        .into_iter()
        .next()
        .map(|adapter| (adapter.attach_vm)(resources_key, callbacks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::binary::alloc_sub_bin_raw;
    use dreamvm_core_heap::portable_hash::phash2_turn_read;
    use dreamvm_core_word::AtomLimit;

    /// An iolist whose fragment alone would overrun the output cap is refused before
    /// the fragment is inspected: here an unaligned window whose claimed length
    /// is over `MAX_NIF_BINARY_BYTES` and past its backing, so inspecting it would fail
    /// `BadArg` and realigning it would allocate the full window first. Every site
    /// refuses it: as the whole argument, as the first fragment, after a byte, and
    /// after a valid fragment, including one that only reaches the cap in total.
    #[test]
    fn an_iolist_fragment_past_the_output_cap_is_refused_before_it_is_read() {
        let mut arena = DetachedArena::new();
        arena.run(|env| {
            let lists = {
                let mut st = env.0.state.borrow_mut();
                let heap = &mut st.heap;
                let backing = alloc_binary_raw(heap, &[0xA5; 16]);
                let window =
                    alloc_sub_bin_raw(heap, 0, 3, backing, 0, MAX_NIF_BINARY_BYTES + 1).unwrap();
                // Within the cap alone, over it after the 16 valid bytes before it.
                let at_cap =
                    alloc_sub_bin_raw(heap, 0, 3, backing, 0, MAX_NIF_BINARY_BYTES).unwrap();
                let valid = alloc_binary_raw(heap, &[1; 16]);
                let window_tail = heap.alloc_cons(window, RawWord::nil());
                let at_cap_tail = heap.alloc_cons(at_cap, RawWord::nil());
                [
                    window,
                    window_tail,
                    heap.alloc_cons(RawWord::small(1), window_tail),
                    heap.alloc_cons(valid, window_tail),
                    heap.alloc_cons(valid, at_cap_tail),
                ]
            };
            for list in lists {
                let flat = NifBinary::from_iolist(NifTerm { env, raw: list });
                assert!(
                    matches!(flat, Err(NifError::RaiseAtom("system_limit"))),
                    "{:?}",
                    flat.map(|b| b.len())
                );
            }
        });
    }

    /// A native record hashes through the bridge as it does through the VM's portable
    /// hash, and a different field value hashes differently.
    #[test]
    fn a_native_record_hashes_through_the_bridge_like_the_vm_hash() {
        let atoms = AtomTable::with_bootstrap();
        // The fields are defined in the reverse of their atom-table order, so a hash
        // that read both in one order would differ from the VM's.
        let (module, name, f2, f1) = (
            atoms.intern("rec_mod"),
            atoms.intern("rec_name"),
            atoms.intern("alpha"),
            atoms.intern("zeta"),
        );
        assert!(f2 < f1);
        let mut owner = RegionOwner::with_capacity(256, 0);
        let (records, _) = owner
            .with_heap_mut(|heap| {
                let mut build = |second: i64| {
                    let keys = alloc_flatmap_keys(heap, &[RawWord::atom(f1), RawWord::atom(f2)]);
                    let top = heap.young_top;
                    heap.young[top..top + 5].copy_from_slice(&[
                        RawWord::native_rec_header(2, true),
                        RawWord((u64::from(module) << 32) | u64::from(name)),
                        keys,
                        RawWord::small(1),
                        RawWord::small(second),
                    ]);
                    heap.young_top = top + 5;
                    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
                };
                [build(2), build(3)]
            })
            .unwrap();
        let vm = records.map(|rec| {
            owner
                .with_turn_read(rec, |read, _| phash2_turn_read(read, &atoms, rec))
                .unwrap()
                .expect("the VM hash reads a native record")
        });
        let (bridge, _) = owner
            .with_nif_env(&atoms, ResourceTableRef::None, None, |env| {
                records.map(|rec| env.brand_raw(rec).hash_phash2())
            })
            .unwrap();
        assert_eq!(bridge.map(Result::ok), vm.map(Some));
        assert_ne!(vm[0], vm[1]);
    }

    /// A match context in `SPACE_OLD` whose cursor advance is still queued in the
    /// source scope's `old_writes` copies with the advanced cursor, not the stale one in
    /// its own words.
    #[test]
    fn a_detached_slab_copies_the_queued_old_space_match_cursor() {
        use crate::RegionOwnerBifExt;
        use dreamvm_core_heap::bs_match::{bs_get_u8_raw, bs_start_match_raw};

        let wire: Vec<u8> = (0..16).collect();
        let mut owner = RegionOwner::with_capacity(256, 512);
        let (mut mctx, overflow) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &wire);
                bs_start_match_raw(heap, bin).unwrap()
            })
            .unwrap();
        owner.collect_minor(core::slice::from_mut(&mut mctx), overflow.as_ref());
        owner.collect_minor(core::slice::from_mut(&mut mctx), None);
        assert_eq!(mctx.ptr_space(), SPACE_OLD);

        owner
            .with_bif_ctx(|ctx| {
                assert_eq!(
                    bs_get_u8_raw(&mut ctx.heap, mctx).unwrap().as_small(),
                    Some(0)
                );
                assert!(ctx.heap.old_writes.is_some());
                let slab = DetachedTermSlab::from_heap(&ctx.heap, mctx).unwrap();
                assert_eq!(slab.root.ptr_space(), SPACE_DETACHED);
                let copied = &slab.words[slab.root.ptr_index()..][..4];
                assert_eq!(copied[0], RawWord::match_ctx_header());
                assert_eq!(copied[2].0, 8, "the copy holds the advanced bit cursor");
            })
            .unwrap();
    }

    /// A copy that fails partway leaves the destination arena where it found it: the
    /// words, off-heap binary slots, cold custody, binary pressure and resource
    /// keep-refs it took are released, so a destination that never collects leaks
    /// nothing and a retry does not build on an abandoned half.
    #[test]
    fn a_failed_detached_save_restores_the_destination_allocation_state() {
        let src_atoms = Arc::new(AtomTable::with_bootstrap());
        let only_in_src = src_atoms.intern("only_in_src");
        let resources = Arc::new(SharedColdResourceTable::new());
        let mut src = DetachedArena::with_atoms_and_resources(src_atoms, Arc::clone(&resources));

        // A destination atom table with no room for `only_in_src`.
        let dst_atoms = Arc::new(AtomTable::with_limit(AtomLimit::from_exact_cap(
            BOOTSTRAP_ATOMS.len() as u32 + 8,
        )));
        let mut filler = 0;
        while dst_atoms.try_intern(&format!("filler_{filler}")).is_ok() {
            filler += 1;
        }
        let mut dst = DetachedArena::with_atoms_and_resources(dst_atoms, resources);
        dst.ensure_initial_capacity(64);

        // The destination already holds a saved resource and refc binary.
        src.run(|env| {
            let resource = env.alloc_resource(1_u32).unwrap().encode(env).raw;
            let mut st = env.0.state.borrow_mut();
            let big = alloc_binary_raw(&mut st.heap, &[1; 200]);
            let list = st.heap.alloc_cons(big, RawWord::nil());
            let list = st.heap.alloc_cons(resource, list);
            drop(st);
            dst.save(NifTerm { env, raw: list }).unwrap();
        });
        let young_top = dst.young_top;
        let slots = dst.bins.slots.len();
        let live_bins = dst.bins.active_count();
        let cold_len = dst.cold.len();
        let pressure = dst.bin_vheap_young;
        let kept_len = dst.kept_handles.as_ref().map_or(0, HashMap::len);
        assert_eq!((live_bins, cold_len, kept_len), (1, 1, 1));
        assert!(pressure > 0);

        let failed = src.run(|env| {
            // `[Resource, <<200 bytes>>, only_in_src]`: the resource and the refc
            // binary copy before the atom is refused.
            let resource = env.alloc_resource(7_u32).unwrap().encode(env).raw;
            let list = {
                let mut st = env.0.state.borrow_mut();
                let big = alloc_binary_raw(&mut st.heap, &[7; 200]);
                let tail = st
                    .heap
                    .alloc_cons(RawWord::atom(only_in_src), RawWord::nil());
                let tail = st.heap.alloc_cons(big, tail);
                st.heap.alloc_cons(resource, tail)
            };
            dst.save(NifTerm { env, raw: list })
        });
        assert!(
            matches!(failed, Err(NifError::RaiseAtom("system_limit"))),
            "{:?}",
            failed.map(|_| ())
        );
        assert_eq!(dst.young_top, young_top);
        assert!(dst.overflow.is_none());
        assert_eq!(dst.bins.slots.len(), slots);
        assert_eq!(dst.bins.active_count(), live_bins);
        assert_eq!(dst.cold.len(), cold_len);
        assert_eq!(dst.bin_vheap_young, pressure);
        assert!(!dst.needs_gc);
        assert_eq!(dst.kept_handles.as_ref().map_or(0, HashMap::len), kept_len);
    }

    /// Keys that share a hash are told apart by exact term order, whatever else
    /// collides: distinct keys all pass and a duplicate inside a run is found.
    #[test]
    fn duplicate_detection_handles_runs_of_colliding_hashes() {
        let mut arena = DetachedArena::new();
        arena.run(|env| {
            let float_one = env.0.state.borrow_mut().heap.alloc_float(1.0);
            let ints: Vec<i64> = (0..40).chain([1, 2]).collect();
            let pairs: Vec<(RawWord, RawWord)> = ints
                .iter()
                .map(|k| (k.encode(env).raw, RawWord::nil()))
                .collect();
            let st = env.0.state.borrow();
            let check = |pairs: &[(RawWord, RawWord)], hash_of: &dyn Fn(usize) -> u64| {
                let mut hashed: Vec<(u64, usize)> =
                    (0..pairs.len()).map(|i| (hash_of(i), i)).collect();
                has_duplicate_key(&st.heap, st.atoms, pairs, &mut hashed)
            };
            let one_run = |_: usize| 7;
            let two_runs = |i: usize| (ints[i] % 2) as u64;
            // Forty distinct keys collide in one run, then in two.
            assert!(!check(&pairs[..40], &one_run));
            assert!(!check(&pairs[..40], &two_runs));
            // A repeated key collides with its first occurrence, whatever lies between.
            assert!(check(&pairs[..41], &one_run));
            assert!(check(&pairs, &two_runs));
            // `1.0` is not `=:=` to `1`, though they order together: a run holding one of
            // each has no duplicate until `1` repeats.
            let one = pairs[1];
            let mixed = [one, (float_one, RawWord::nil())];
            assert!(!check(&mixed, &one_run));
            assert!(check(&[mixed[0], mixed[1], one], &one_run));
        });
    }

    /// Two distinct match contexts over one binary order together without being
    /// exactly equal, so a sort can leave `[A, B, A]` with its equal keys apart.
    #[test]
    fn duplicate_detection_sees_equal_keys_split_by_order_equal_ones() {
        use dreamvm_core_heap::bs_match::bs_start_match_raw;

        let mut arena = DetachedArena::new();
        arena.run(|env| {
            let mut st = env.0.state.borrow_mut();
            let bin = alloc_binary_raw(&mut st.heap, &[1, 2, 3, 4]);
            let a = bs_start_match_raw(&mut st.heap, bin).unwrap();
            let b = bs_start_match_raw(&mut st.heap, bin).unwrap();
            assert_ne!(a, b);
            let nil = RawWord::nil();
            let check = |keys: &[RawWord]| {
                let pairs: Vec<(RawWord, RawWord)> = keys.iter().map(|&k| (k, nil)).collect();
                let mut hashed: Vec<(u64, usize)> = (0..pairs.len()).map(|i| (7, i)).collect();
                has_duplicate_key(&st.heap, st.atoms, &pairs, &mut hashed)
            };
            assert!(!check(&[a, b]));
            // Whatever order the sort leaves them in, the repeated key is found.
            assert!(check(&[a, b, a]));
            assert!(check(&[b, a, b]));
            assert!(check(&[a, b, b]));
        });
    }

    /// Keys are told apart by their hash with an exact comparison only on a hash
    /// match, so a duplicate is refused at any size and distinct keys all pass.
    #[test]
    fn map_construction_refuses_duplicate_keys_at_every_size() {
        let mut arena = DetachedArena::new();
        arena.run(|env| {
            for n in [2_i64, 32, 33, 500] {
                let keys: Vec<NifTerm<'_>> = (0..n).map(|k| k.encode(env)).collect();
                let vals = keys.clone();
                let map = NifTerm::map_from_arrays(env, &keys, &vals).unwrap();
                assert_eq!(map.map_size().unwrap(), n as usize);

                let mut dup = keys.clone();
                let mut dup_vals = vals.clone();
                dup.push(keys[(n / 2) as usize]);
                dup_vals.push(vals[0]);
                assert!(matches!(
                    NifTerm::map_from_arrays(env, &dup, &dup_vals),
                    Err(NifError::BadArg)
                ));
            }
        });
    }
}
