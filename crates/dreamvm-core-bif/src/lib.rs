#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-bif` (Layer 11)
//!
//! Zero-`dyn`, single-register `BifRet<'call>` (a transparent `8 B` value, `ERR_SENTINEL_TAG = 0x7D`,
//! zero `sret` stack spills), invariant `'call`-branded `BifVal<'call>` and `BifCtx<'call>`,
//! zero-copy in-heap `BifCtx::split_young_for_write` (`young.split_at_mut(young_top)`),
//! Never-type (`!`) infallible BIF adapters, and core BIFs (`hd/1`, `tl/1`,
//! `element/2`, `map_get/2`, `map_put/3`, `byte_size/1`, `binary_part/3`, `ws_mask_xor4/2`).

use core::hint::cold_path;
use core::marker::PhantomData;

pub mod canonical_bifs;
pub mod declaration;
pub mod dev_abi;
pub mod dist_entries;
pub mod extensions;
pub mod match_spec;
pub mod persistent_term_bifs;
pub mod registry;
pub mod sandbox;
#[doc(hidden)]
pub mod scheduler_thread;
pub mod term_ops;
pub mod term_view;
pub mod turn_signals;
pub mod yielding;
pub use declaration::BifDeclaration;
pub use extensions::{ExtensionError, InitialExtensions, VmExtensions};
pub use registry::{
    AdaptiveBifStats, CORE_BIF_TABLE, CoreBifContinuation, CoreBifEntry, CoreBifEnv, CoreBifFn,
    CoreBifMeta, CoreBifParksCaller, CoreBifRegistration, CoreBifRegistry, CoreBifRowSnapshot,
    CoreBifTableContribution, CoreYieldingHooks, FairnessWarningNotice, MAX_ADAPTIVE_BIF_REDS,
    PreparedReentrantBox, ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr,
    ReentrantStartFn, ReentrantStartOutcome, SLICE_OVERRUN_THRESHOLD_NS, TARGET_NS_PER_RED,
    WARMUP_STAGE_WARMED, register_core_yielding_hooks,
};
pub use sandbox::{
    AllowedModules, BIF_VISIBILITY_DYNAMIC_BIT, BIF_VISIBILITY_MAX_STATIC_SLOTS, BifVisibilityMask,
    SandboxPolicy, SandboxPolicyError, SandboxSurface, TRUSTED_BIF_VISIBILITY_MASK,
    required_surface_for_mfa, required_surface_for_module,
};

pub use term_view::{
    AtomMapSchema, AtomView, BigIntRef, BytesView, FlatMapValues, IntView, ListIter, ListView,
    MapView, TermView, TupleView,
};

pub mod nif_rustler_bridge;

use dreamvm_core_heap::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, binary_byte_size_raw, binary_part_signed_raw,
    bs_append_bytes_raw, sub_binary_slice_raw, try_alloc_binary_raw,
};
use dreamvm_core_heap::bs_match::{
    bs_get_binary_bytes_raw, bs_get_u8_raw, bs_get_u16_be_raw, bs_get_u32_be_raw,
    bs_start_match_raw, bs_test_tail_raw, extract_aligned_bytes_in_heap,
};
use dreamvm_core_heap::flatmap::{flatmap_or_hamt_get_in_heap, update_map_exact_raw};
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::{HeapErr, HeapMut, OffHeapBinTable, OverflowScratch, RegionOwner};
use dreamvm_core_word::{
    AtomTable, ERR_SENTINEL_TAG, HDR_HEAP_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SMALL_MAX,
    SMALL_MIN, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
    TAG_TUPLE,
};

use term_ops::admit_words;

/// Capability for VM code that is trusted to uphold raw word provenance.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct BifRawToken(());

/// Available to VM components that depend on the raw ABI directly.
#[doc(hidden)]
pub const BIF_RAW: BifRawToken = BifRawToken(());

/// A handle to a BEAM term, valid until the native function that received or built it
/// returns. Allocating on the heap does not invalidate it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct BifVal<'call> {
    raw: RawWord,
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
}

impl<'call> BifVal<'call> {
    /// For the VM's own crates. The compiler cannot check that `raw` belongs to this call:
    /// a word kept from another call names whatever now sits at that address.
    #[doc(hidden)]
    #[inline(always)]
    pub const fn from_raw_unchecked_call(_: BifRawToken, raw: RawWord) -> Self {
        Self {
            raw,
            _brand: PhantomData,
        }
    }

    #[doc(hidden)]
    #[inline(always)]
    pub const fn raw(self, _: BifRawToken) -> RawWord {
        self.raw
    }

    /// Packs a 61-bit signed small integer (`SMALL_MIN..=SMALL_MAX`).
    ///
    /// Callers with arbitrary `i64` values must use `RawWord::try_from_i64` or
    /// `dreamvm_core_heap::bigint::from_i64`.
    #[inline(always)]
    pub const fn small(_: BifRawToken, val: i64) -> Self {
        debug_assert!(
            val >= SMALL_MIN && val <= SMALL_MAX,
            "BifVal::small requires value in SMALL_MIN..=SMALL_MAX"
        );
        Self::from_raw_unchecked_call(BIF_RAW, RawWord::small(val))
    }

    #[inline(always)]
    pub const fn atom(_: BifRawToken, index: u32) -> Self {
        Self::from_raw_unchecked_call(BIF_RAW, RawWord::atom(index))
    }

    #[inline(always)]
    pub const fn pid(_: BifRawToken, local_id: u32, generation: u16) -> Self {
        Self::from_raw_unchecked_call(BIF_RAW, RawWord::pid(local_id, generation))
    }

    #[inline(always)]
    pub const fn nil() -> Self {
        Self::from_raw_unchecked_call(BIF_RAW, RawWord::nil())
    }

    /// Whether this is the empty list, which ends every proper list.
    #[inline(always)]
    #[must_use]
    pub const fn is_nil(self) -> bool {
        self.raw.is_nil()
    }

    #[inline(always)]
    pub const fn as_small(self) -> Option<i64> {
        self.raw.as_small()
    }

    #[inline(always)]
    pub const fn as_atom(self, _: BifRawToken) -> Option<u32> {
        self.raw.as_atom()
    }
}

/// Compact BIF error reason encoded in `bits 8..16` of `ERR_SENTINEL_TAG` (`0x7D`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum BifErr {
    BadArg = 1,
    BadArity = 2,
    BadMap = 3,
    BadKey = 4,
    SystemLimit = 5,
    BadArith = 6,
}

impl BifErr {
    #[inline(always)]
    pub const fn from_code(code: u8) -> Self {
        match code {
            2 => Self::BadArity,
            3 => Self::BadMap,
            4 => Self::BadKey,
            5 => Self::SystemLimit,
            6 => Self::BadArith,
            _ => Self::BadArg,
        }
    }

    #[inline(always)]
    pub const fn from_heap_err(err: HeapErr) -> Self {
        match err {
            HeapErr::BadArg => Self::BadArg,
            HeapErr::BadArity => Self::BadArity,
            HeapErr::BadMap => Self::BadMap,
            HeapErr::BadKey => Self::BadKey,
            HeapErr::SystemLimit => Self::SystemLimit,
        }
    }
}

/// Single-register BIF return value: a transparent eight-byte value with no
/// unconditional `rax` register guarantee. Encodes errors via `ERR_SENTINEL_TAG`
/// (`0x7D`, `cmp al, 0x7d`), completely eliminating
/// System V `sret` hidden-pointer stack spills across every BIF call boundary.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct BifRet<'call> {
    raw: u64,
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
}

const _: () = assert!(core::mem::size_of::<BifRet<'static>>() == 8);

impl<'call> BifRet<'call> {
    #[inline(always)]
    pub const fn ok(val: BifVal<'call>) -> Self {
        Self {
            raw: val.raw.0,
            _brand: PhantomData,
        }
    }

    #[inline(always)]
    pub const fn err(kind: BifErr) -> Self {
        Self {
            raw: ((kind as u64) << 8) | ERR_SENTINEL_TAG,
            _brand: PhantomData,
        }
    }

    /// Converts a Rust `1.100.0` infallible `Result<BifVal<'call>, !>` into `BifRet<'call>`
    /// with zero error-branch codegen.
    #[inline(always)]
    pub fn from_infallible(res: Result<BifVal<'call>, !>) -> Self {
        match res {
            Ok(val) => Self::ok(val),
        }
    }

    #[inline(always)]
    pub const fn from_heap_result(_: BifRawToken, res: Result<RawWord, HeapErr>) -> Self {
        match res {
            Ok(raw) => Self::ok(BifVal::from_raw_unchecked_call(BIF_RAW, raw)),
            Err(e) => Self::err(BifErr::from_heap_err(e)),
        }
    }

    #[inline(always)]
    pub const fn is_err(self) -> bool {
        (self.raw & 0xFF) == ERR_SENTINEL_TAG
    }

    /// Returns the raw 8-bit error subcode when `self.is_err()`, preserving extended codes
    /// such as `COLD_ERR_CODE` (`7`) without collapsing them to `BifErr::BadArg`.
    #[inline(always)]
    pub const fn err_code(self) -> Option<u8> {
        if (self.raw & 0xFF) == ERR_SENTINEL_TAG {
            Some(((self.raw >> 8) & 0xFF) as u8)
        } else {
            None
        }
    }

    /// Cold-outcome sentinel subcode (`0x77D` in `%rax`).
    pub const COLD_ERR_CODE: u8 = 7;

    /// Returns the single-register cold-outcome sentinel (`0x77D`).
    #[inline(always)]
    pub const fn cold_outcome(_: BifRawToken) -> Self {
        Self {
            raw: ((Self::COLD_ERR_CODE as u64) << 8) | ERR_SENTINEL_TAG,
            _brand: PhantomData,
        }
    }

    /// Returns `true` when `self` carries the cold-outcome sentinel (`0x77D`).
    #[inline(always)]
    pub const fn is_cold_outcome(self) -> bool {
        self.raw == ((Self::COLD_ERR_CODE as u64) << 8) | ERR_SENTINEL_TAG
    }

    #[inline(always)]
    pub const fn into_result(self) -> Result<BifVal<'call>, BifErr> {
        if (self.raw & 0xFF) == ERR_SENTINEL_TAG {
            let code = ((self.raw >> 8) & 0xFF) as u8;
            Err(BifErr::from_code(code))
        } else {
            Ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord(self.raw)))
        }
    }
}

/// Immutable heap-read view yielded simultaneously alongside `&mut young_free` via
/// `BifCtx::split_young_for_write` (`young.split_at_mut(young_top)`).
#[derive(Clone, Copy)]
pub struct SplitBifRead<'a> {
    pub young_ro: &'a [RawWord],
    pub old: &'a [RawWord],
    pub lit: &'a [RawWord],
    pub bins: &'a OffHeapBinTable,
}

impl<'a> SplitBifRead<'a> {
    #[inline(always)]
    pub fn object_tail(&self, ptr: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (ptr.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        let slice = match ((ptr.0 >> 3) as usize) & 0b11 {
            SPACE_YOUNG => self.young_ro,
            SPACE_OLD => self.old,
            SPACE_LITERAL => self.lit,
            _ => return None,
        };
        slice.get((ptr.0 >> 5) as usize..)
    }
}

/// Default per-turn reduction budget for standalone contexts (`CONTEXT_REDS`).
const DEFAULT_SLICE_REDUCTIONS: u32 = 4_000;

/// Pre-sliced BIF execution context wrapping `HeapMut<'call>` with an invariant `'call` brand.
pub struct BifCtx<'call> {
    pub heap: HeapMut<'call>,
    /// Calling actor's live remaining reduction budget for the current turn.
    pub reductions_remaining: u32,
    /// Additional reductions billed directly by the BIF body (`ctx.charge_*`), avoiding TLS.
    pub extra_reds: u32,
    /// Deep input byte weight observed during a BIF traversal (such as lists or nested tuples
    /// whose size `shallow_args_byte_weight` cannot inspect in `O(1)` before dispatch).
    pub input_bytes_hint: u64,
    /// Optional per-VM filesystem subsystem handle (`Arc<CoreFileRegistry>`).
    pub file_subsystem: Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
    /// Optional per-VM socket subsystem handle (`Arc<CoreSocketRegistry>`).
    pub socket_subsystem: Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
    /// Whether this dispatch site can park the caller on a trap / dirty job (`false`
    /// inside unsynchronized JIT fast-BIF probes, where parking BIFs decline cleanly).
    pub can_park: bool,
    /// See [`CoreBifEnv::can_suspend_reentrant`].
    pub can_suspend_reentrant: bool,
    /// Reusable per-actor dirty-BIF slot handle moved in/out of `ColdSuspendedState`
    /// across synchronized BIF calls.
    pub dirty_slot: Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
    _brand: PhantomData<fn(&'call ()) -> &'call ()>,
}

/// Extension trait opening a `'call`-branded `BifCtx` on `RegionOwner`.
pub trait RegionOwnerBifExt {
    /// Opens a `'call`-branded [`BifCtx`] over the region's whole young slice.
    /// Writes that do not fit spill into [`OverflowScratch`] instead of
    /// failing the turn. Returns `None` when the region's watermarks are
    /// already inconsistent with their storage: `old_top > old.len()` or
    /// `young_top > young.len()`.
    fn with_bif_ctx<R>(
        &mut self,
        f: impl for<'call> FnOnce(&mut BifCtx<'call>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)>;
}

impl RegionOwnerBifExt for RegionOwner {
    #[inline(always)]
    fn with_bif_ctx<R>(
        &mut self,
        f: impl for<'call> FnOnce(&mut BifCtx<'call>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)> {
        let old = self.old.get(..self.old_top)?;
        let young_top = self.young_top;
        if young_top > self.young.len() {
            return None;
        }
        let mut ctx = BifCtx {
            heap: HeapMut {
                young: &mut self.young[..],
                young_top,
                old,
                lit: &self.lit,
                bins: &mut self.bins,
                cold: &mut self.cold,
                bin_vheap_young: self.bin_vheap_young,
                bin_vheap_limit: self.bin_vheap_limit,
                needs_gc: self.needs_gc,
                overflow: None,
                old_writes: None,
                lit_upgrade: None,
            },
            reductions_remaining: DEFAULT_SLICE_REDUCTIONS,
            extra_reds: 0,
            input_bytes_hint: 0,
            file_subsystem: None,
            socket_subsystem: None,
            can_park: true,
            can_suspend_reentrant: false,
            dirty_slot: None,
            _brand: PhantomData,
        };
        let out = f(&mut ctx);
        let lit_upgrade = ctx.heap.lit_upgrade;
        let old_writes = ctx.heap.old_writes;
        let overflow = ctx.heap.overflow;
        self.young_top = ctx.heap.young_top;
        self.bin_vheap_young = ctx.heap.bin_vheap_young;
        self.needs_gc = ctx.heap.needs_gc;
        if let Some(writes) = old_writes {
            self.apply_old_writes(&writes);
        }
        if let Some(lit) = lit_upgrade {
            self.adopt_literals(&lit);
        }
        Some((out, overflow))
    }
}

impl<'call> BifCtx<'call> {
    #[doc(hidden)]
    #[inline(always)]
    pub fn brand_raw(&self, raw: RawWord) -> BifVal<'call> {
        BifVal::from_raw_unchecked_call(BIF_RAW, raw)
    }

    /// Nanoseconds of Erlang monotonic time, as `erlang:monotonic_time(nanosecond)`
    /// returns. Only the difference between two readings means something; a reading can be
    /// negative.
    ///
    /// Like the other clocks here, it reads the calling VM's clock. That is a virtual one
    /// in a simulation or a sandbox, and in a deterministic simulation reading it can
    /// advance it.
    #[must_use]
    pub fn monotonic_ns(&self) -> i64 {
        dreamvm_core_heap::clock::monotonic_time_ns()
    }

    /// Nanoseconds since the VM's monotonic clock started, never negative.
    #[must_use]
    pub fn elapsed_monotonic_ns(&self) -> u128 {
        dreamvm_core_heap::clock::elapsed_monotonic_ns()
    }

    /// Nanoseconds since the Unix epoch, as `erlang:system_time(nanosecond)` returns.
    #[must_use]
    pub fn system_time_ns(&self) -> i64 {
        dreamvm_core_heap::clock::system_time_ns()
    }

    /// Charges additional reductions proportional to processed/emitted bytes (`bytes >> 8`).
    #[inline(always)]
    pub fn charge_bytes(&mut self, bytes: usize) {
        let extra = u32::try_from(bytes >> 8).unwrap_or(u32::MAX);
        self.extra_reds = self.extra_reds.saturating_add(extra);
    }

    /// Charges additional reductions proportional to processed items (`items >> 5`).
    #[inline(always)]
    pub fn charge_items(&mut self, items: usize) {
        let extra = u32::try_from(items >> 5).unwrap_or(u32::MAX);
        self.extra_reds = self.extra_reds.saturating_add(extra);
    }

    /// Charges an explicit number of additional reductions (`reds`).
    #[inline(always)]
    pub fn charge_work(&mut self, reds: u32) {
        self.extra_reds = self.extra_reds.saturating_add(reds);
    }

    /// Records traversed deep input bytes so adaptive BIF calibration classifies deep list or
    /// nested-tuple walks under `per_kb_cost` (`>= 512 B`) rather than `< 512 B` `base_cost`.
    #[inline(always)]
    pub fn note_input_bytes(&mut self, bytes: u64) {
        self.input_bytes_hint = self.input_bytes_hint.saturating_add(bytes);
    }

    /// Binds per-VM file and socket subsystem handles onto this `'call` scope.
    #[inline(always)]
    pub fn set_subsystems(
        &mut self,
        file_subsystem: Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
        socket_subsystem: Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
    ) {
        self.file_subsystem = file_subsystem;
        self.socket_subsystem = socket_subsystem;
    }

    #[inline(always)]
    pub fn has_overflow(&self) -> bool {
        self.heap.has_overflow()
    }

    /// Splits `self.heap.young` at `young_top` (`young.split_at_mut(young_top)`), lending
    /// `SplitBifRead` over `[young_ro, old, lit, bins]` AND `&mut [RawWord]` `young_free`
    /// simultaneously with **zero temporary `Vec` copies** and **zero `unsafe`**!
    #[inline(always)]
    pub fn split_young_for_write(&mut self) -> Option<(SplitBifRead<'_>, &mut [RawWord], usize)> {
        let top = self.heap.young_top;
        if top > self.heap.young.len() {
            return None;
        }
        let (young_ro, young_free) = self.heap.young.split_at_mut(top);
        let read = SplitBifRead {
            young_ro,
            old: self.heap.old,
            lit: self.heap.lit.newest(self.heap.lit_upgrade.as_ref()),
            bins: self.heap.bins,
        };
        Some((read, young_free, top))
    }

    /// Publishes the initialized young watermark after writes into the
    /// `young_free` slice handed out by [`Self::split_young_for_write`]:
    /// with that split's `top`, `top <= new_top <= top + young_free.len()`,
    /// and every word in `[top, new_top)` must already hold a complete
    /// object, so the owner reads a fully initialized extent on return.
    #[inline(always)]
    pub fn advance_young_top(&mut self, new_top: usize) {
        self.heap.young_top = new_top;
    }

    #[inline(always)]
    pub fn as_cons(&self, val: BifVal<'call>) -> Option<(BifVal<'call>, BifVal<'call>)> {
        let pair = self.heap.object_tail(val.raw, TAG_CONS)?.get(..2)?;
        Some((
            BifVal::from_raw_unchecked_call(BIF_RAW, pair[0]),
            BifVal::from_raw_unchecked_call(BIF_RAW, pair[1]),
        ))
    }

    #[inline(always)]
    pub fn cons(&mut self, head: BifVal<'call>, tail: BifVal<'call>) -> BifVal<'call> {
        BifVal::from_raw_unchecked_call(BIF_RAW, self.heap.alloc_cons(head.raw, tail.raw))
    }

    #[inline(always)]
    pub fn tuple2(&mut self, a: BifVal<'call>, b: BifVal<'call>) -> BifVal<'call> {
        BifVal::from_raw_unchecked_call(BIF_RAW, self.heap.alloc_tuple2(a.raw, b.raw))
    }

    #[doc(hidden)]
    #[inline]
    pub fn try_cons(
        &mut self,
        head: BifVal<'call>,
        tail: BifVal<'call>,
    ) -> Result<BifVal<'call>, BifErr> {
        admit_words(&mut self.heap, 2, &[head.raw, tail.raw])?;
        Ok(self.cons(head, tail))
    }

    #[doc(hidden)]
    #[inline]
    pub fn try_tuple2(
        &mut self,
        a: BifVal<'call>,
        b: BifVal<'call>,
    ) -> Result<BifVal<'call>, BifErr> {
        admit_words(&mut self.heap, 3, &[a.raw, b.raw])?;
        Ok(self.tuple2(a, b))
    }

    #[doc(hidden)]
    #[inline]
    pub fn try_tuple3(
        &mut self,
        a: BifVal<'call>,
        b: BifVal<'call>,
        c: BifVal<'call>,
    ) -> Result<BifVal<'call>, BifErr> {
        let words = [a.raw, b.raw, c.raw];
        admit_words(&mut self.heap, 4, &words)?;
        let raw = self.heap.alloc_tuple(&words);
        Ok(self.brand_raw(raw))
    }

    pub fn tuple(&mut self, elems: &[BifVal<'call>]) -> BifVal<'call> {
        let raw_elems: Vec<RawWord> = elems.iter().map(|e| e.raw).collect();
        BifVal::from_raw_unchecked_call(BIF_RAW, self.heap.alloc_tuple(&raw_elems))
    }

    #[inline(always)]
    pub fn binary(&mut self, bytes: &[u8]) -> BifVal<'call> {
        BifVal::from_raw_unchecked_call(BIF_RAW, alloc_binary_raw(&mut self.heap, bytes))
    }

    /// [`Self::binary`], or [`BifErr::SystemLimit`] for more than
    /// [`MAX_BINARY_BYTES`](term_ops::MAX_BINARY_BYTES) bytes or when the heap or the
    /// isolate's memory quota has no room.
    pub fn try_binary(&mut self, bytes: &[u8]) -> Result<BifVal<'call>, BifErr> {
        if bytes.len() > term_ops::MAX_BINARY_BYTES {
            return Err(BifErr::SystemLimit);
        }
        try_alloc_binary_raw(&mut self.heap, bytes)
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .map_err(BifErr::from_heap_err)
    }

    /// [`Self::tuple`], or [`BifErr::SystemLimit`] for more than
    /// [`MAX_TUPLE_ARITY`](term_ops::MAX_TUPLE_ARITY) elements or when the heap or the
    /// isolate's memory quota has no room.
    pub fn try_tuple(&mut self, elems: &[BifVal<'call>]) -> Result<BifVal<'call>, BifErr> {
        if elems.is_empty() {
            return Ok(BifVal::from_raw_unchecked_call(
                BIF_RAW,
                RawWord::EMPTY_TUPLE,
            ));
        }
        if elems.len() > term_ops::MAX_TUPLE_ARITY {
            return Err(BifErr::SystemLimit);
        }
        let words: Vec<RawWord> = elems.iter().map(|e| e.raw).collect();
        admit_words(&mut self.heap, 1 + words.len(), &words)?;
        Ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            self.heap.alloc_tuple(&words),
        ))
    }

    /// Builds a proper list, or [`BifErr::SystemLimit`] for more than
    /// [`MAX_CONTAINER_LEN`](term_ops::MAX_CONTAINER_LEN) elements or when the heap or the
    /// isolate's memory quota has no room.
    pub fn try_list(&mut self, elems: &[BifVal<'call>]) -> Result<BifVal<'call>, BifErr> {
        if elems.is_empty() {
            return Ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::NIL));
        }
        if elems.len() > term_ops::MAX_CONTAINER_LEN {
            return Err(BifErr::SystemLimit);
        }
        let words: Vec<RawWord> = elems.iter().map(|e| e.raw).collect();
        admit_words(&mut self.heap, 2 * words.len(), &words)?;
        Ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            self.heap.alloc_word_list(&words),
        ))
    }

    /// Builds a float. [`BifErr::BadArg`] for NaN and the infinities, which BEAM floats
    /// cannot hold; [`BifErr::SystemLimit`] when the heap or the isolate's memory quota
    /// has no room.
    pub fn try_float(&mut self, value: f64) -> Result<BifVal<'call>, BifErr> {
        if !value.is_finite() {
            return Err(BifErr::BadArg);
        }
        admit_words(&mut self.heap, 2, &[])?;
        Ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            self.heap.alloc_float(value),
        ))
    }
}

// ============================================================================
// Core Single-Word BIFs (eight-byte `BifRet<'call>`)
// ============================================================================

/// The two words of a direct (non-overflow) cons cell `w`, or `None` when its
/// space or extent is not a two-word cell of this heap.
#[inline(always)]
fn direct_cons_cell<'h>(ctx: &'h BifCtx<'_>, w: u64) -> Option<&'h [RawWord; 2]> {
    let space: &[RawWord] = match ((w >> 3) as usize) & 0b11 {
        SPACE_YOUNG => ctx.heap.young.get(..ctx.heap.young_top)?,
        SPACE_OLD => ctx.heap.old,
        SPACE_LITERAL => ctx.heap.effective_lit(),
        _ => return None,
    };
    space.get((w >> 5) as usize..)?.first_chunk::<2>()
}

/// `erlang:hd/1`: the head of a list cell; overflow-space cells take a cold path.
#[inline(always)]
pub fn bif_hd<'call>(ctx: &BifCtx<'call>, list: BifVal<'call>) -> BifRet<'call> {
    let w = list.raw.0;
    if (w & TAG_MASK) == TAG_CONS {
        return match direct_cons_cell(ctx, w) {
            Some(&[head, _]) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, head)),
            None => BifRet::err(BifErr::BadArg),
        };
    }
    if (w & TAG_MASK) == TAG_OVERFLOW {
        return bif_hd_overflow_slow(ctx, list);
    }
    BifRet::err(BifErr::BadArg)
}

#[inline(never)]
#[cold]
fn bif_hd_overflow_slow<'call>(ctx: &BifCtx<'call>, list: BifVal<'call>) -> BifRet<'call> {
    cold_path();
    match ctx.as_cons(list) {
        Some((head, _)) => BifRet::ok(head),
        None => BifRet::err(BifErr::BadArg),
    }
}

/// `erlang:tl/1`: the tail of a list cell; overflow-space cells take a cold path.
#[inline(always)]
pub fn bif_tl<'call>(ctx: &BifCtx<'call>, list: BifVal<'call>) -> BifRet<'call> {
    let w = list.raw.0;
    if (w & TAG_MASK) == TAG_CONS {
        return match direct_cons_cell(ctx, w) {
            Some(&[_, tail]) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tail)),
            None => BifRet::err(BifErr::BadArg),
        };
    }
    if (w & TAG_MASK) == TAG_OVERFLOW {
        return bif_tl_overflow_slow(ctx, list);
    }
    BifRet::err(BifErr::BadArg)
}

#[inline(never)]
#[cold]
fn bif_tl_overflow_slow<'call>(ctx: &BifCtx<'call>, list: BifVal<'call>) -> BifRet<'call> {
    cold_path();
    match ctx.as_cons(list) {
        Some((_, tail)) => BifRet::ok(tail),
        None => BifRet::err(BifErr::BadArg),
    }
}

/// `erlang:element/2`: 1-based tuple indexing.
#[inline(always)]
pub fn bif_element<'call>(
    ctx: &BifCtx<'call>,
    index_1based: BifVal<'call>,
    tuple: BifVal<'call>,
) -> BifRet<'call> {
    let Some(idx_i64) = index_1based.as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    if idx_i64 <= 0 {
        return BifRet::err(BifErr::BadArg);
    }
    let elem_idx = idx_i64 as usize;
    let Some(tail) = ctx.heap.object_tail(tuple.raw, TAG_TUPLE) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(&hdr) = tail.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return BifRet::err(BifErr::BadArg);
    }
    let arity = RawWord::header_payload(hdr.0);
    if elem_idx > arity {
        return BifRet::err(BifErr::BadArg);
    }
    match tail.get(elem_idx) {
        Some(&word) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, word)),
        None => BifRet::err(BifErr::BadArg),
    }
}

/// `erlang:map_get/2` — looks up `key` in `FlatMap` or `HAMT`, returning `BadMap` / `BadKey` on failure.
#[inline(always)]
pub fn bif_map_get<'call>(
    ctx: &BifCtx<'call>,
    atoms: Option<&AtomTable>,
    key: BifVal<'call>,
    map: BifVal<'call>,
) -> BifRet<'call> {
    BifRet::from_heap_result(
        BIF_RAW,
        flatmap_or_hamt_get_in_heap(&ctx.heap, atoms, map.raw, key.raw),
    )
}

/// `maps:put/3` — functional map insert with automatic `FlatMap(32) -> HAMT(33)` promotion.
#[inline(always)]
pub fn bif_map_put<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: Option<&AtomTable>,
    key: BifVal<'call>,
    val: BifVal<'call>,
    map: BifVal<'call>,
) -> BifRet<'call> {
    BifRet::from_heap_result(
        BIF_RAW,
        map_put_raw(&mut ctx.heap, atoms, map.raw, key.raw, val.raw),
    )
}

/// Inline-cached `%{map | key => new_val}` exact update of an atom key. `ic_slot` caches
/// the key's flatmap position. When the key already holds `new_val` the cached path returns
/// the map itself; otherwise the result is an updated copy.
#[inline(always)]
pub fn bif_update_map_exact<'call>(
    ctx: &mut BifCtx<'call>,
    map: BifVal<'call>,
    key_atom_idx: u32,
    new_val: BifVal<'call>,
    ic_slot: &mut u32,
) -> BifRet<'call> {
    BifRet::from_heap_result(
        BIF_RAW,
        update_map_exact_raw(&mut ctx.heap, map.raw, key_atom_idx, new_val.raw, ic_slot),
    )
}

/// `erlang:byte_size/1` — returns byte size of `HeapBin`, `RefcBin`, or `SubBin`.
#[inline(always)]
pub fn bif_byte_size<'call>(ctx: &BifCtx<'call>, bin: BifVal<'call>) -> BifRet<'call> {
    BifRet::from_heap_result(BIF_RAW, binary_byte_size_raw(&ctx.heap, bin.raw))
}

/// `binary:part/3` — allocates a zero-copy 4-word `SubBin` window (supporting negative `len` per OTP).
#[inline(always)]
pub fn bif_binary_part<'call>(
    ctx: &mut BifCtx<'call>,
    bin: BifVal<'call>,
    pos: BifVal<'call>,
    len: BifVal<'call>,
) -> BifRet<'call> {
    let (Some(pos_i64), Some(len_i64)) = (pos.as_small(), len.as_small()) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        binary_part_signed_raw(&mut ctx.heap, bin.raw, pos_i64, len_i64),
    )
}

/// Zero-copy unsigned `SubBin` slice helper (`<<Header:Pos/binary, Part:Len/binary, _/binary>>`).
#[inline(always)]
pub fn bif_sub_binary_slice<'call>(
    ctx: &mut BifCtx<'call>,
    bin: BifVal<'call>,
    byte_offset: usize,
    byte_len: usize,
) -> BifRet<'call> {
    BifRet::from_heap_result(
        BIF_RAW,
        sub_binary_slice_raw(&mut ctx.heap, bin.raw, byte_offset, byte_len),
    )
}

/// Amortized `O(1)` `bs_append` BIF wrapper.
#[inline(always)]
pub fn bif_bs_append_bytes<'call>(
    ctx: &mut BifCtx<'call>,
    bin: BifVal<'call>,
    extra: &[u8],
) -> BifRet<'call> {
    BifRet::from_heap_result(BIF_RAW, bs_append_bytes_raw(&mut ctx.heap, bin.raw, extra))
}

/// Infallible helper building `{ok, payload}` using Rust `1.100.0` `Result<BifVal, !>`.
#[inline(always)]
pub fn bif_ok_tuple<'call>(
    ctx: &mut BifCtx<'call>,
    ok_atom: BifVal<'call>,
    payload: BifVal<'call>,
) -> BifRet<'call> {
    let infallible: Result<BifVal<'call>, !> = Ok(ctx.tuple2(ok_atom, payload));
    BifRet::from_infallible(infallible)
}

// --- Zero-`ColdSlot` `bs_match` BIF/Opcode Wrappers ---

#[inline(always)]
pub fn bif_bs_start_match<'call>(ctx: &mut BifCtx<'call>, bin: BifVal<'call>) -> BifRet<'call> {
    BifRet::from_heap_result(BIF_RAW, bs_start_match_raw(&mut ctx.heap, bin.raw))
}

#[inline(always)]
pub fn bif_bs_get_u8<'call>(ctx: &mut BifCtx<'call>, mctx: BifVal<'call>) -> BifRet<'call> {
    BifRet::from_heap_result(BIF_RAW, bs_get_u8_raw(&mut ctx.heap, mctx.raw))
}

#[inline(always)]
pub fn bif_bs_get_u16_be<'call>(ctx: &mut BifCtx<'call>, mctx: BifVal<'call>) -> BifRet<'call> {
    BifRet::from_heap_result(BIF_RAW, bs_get_u16_be_raw(&mut ctx.heap, mctx.raw))
}

#[inline(always)]
pub fn bif_bs_get_u32_be<'call>(ctx: &mut BifCtx<'call>, mctx: BifVal<'call>) -> BifRet<'call> {
    BifRet::from_heap_result(BIF_RAW, bs_get_u32_be_raw(&mut ctx.heap, mctx.raw))
}

#[inline(always)]
pub fn bif_bs_get_binary_bytes<'call>(
    ctx: &mut BifCtx<'call>,
    mctx: BifVal<'call>,
    byte_len: usize,
) -> BifRet<'call> {
    BifRet::from_heap_result(
        BIF_RAW,
        bs_get_binary_bytes_raw(&mut ctx.heap, mctx.raw, byte_len),
    )
}

#[inline(always)]
pub fn bif_bs_test_tail(
    ctx: &BifCtx<'_>,
    mctx: BifVal<'_>,
    expected_rem_bits: u64,
) -> Option<bool> {
    bs_test_tail_raw(&ctx.heap, mctx.raw, expected_rem_bits)
}

/// RFC 6455 WebSocket payload masking: XORs `payload_bin` with the repeating 4-byte
/// `mask_u32`. A heap binary that fits in the free young space is read through
/// `BifCtx::split_young_for_write` and masked one 64-bit word at a time straight into a new
/// young heap binary, without an intermediate byte buffer. Other binaries take a cold path
/// that copies their bytes.
#[inline(always)]
pub fn bif_ws_mask_xor4<'call>(
    ctx: &mut BifCtx<'call>,
    payload_bin: BifVal<'call>,
    mask_u32: u32,
) -> BifRet<'call> {
    if let Some((read, young_free, top)) = ctx.split_young_for_write()
        && let Some(src_tail) = read.object_tail(payload_bin.raw, TAG_BOXED)
        && let Some(&hdr_w) = src_tail.first()
    {
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) == HDR_HEAP_BIN {
            let byte_len = RawWord::header_payload(hdr);
            if byte_len <= ON_HEAP_BIN_LIMIT {
                let data_words = byte_len.div_ceil(8);
                let total_words = 1 + data_words;
                if let (Some(src_obj), Some(dst_obj)) = (
                    src_tail.get(..total_words),
                    young_free.get_mut(..total_words),
                ) {
                    let le_mask = mask_u32.swap_bytes() as u64;
                    let mask64 = (le_mask << 32) | le_mask;
                    dst_obj[0] = hdr_w;
                    if let (Some(dst_payload), Some(src_payload)) =
                        (dst_obj.get_mut(1..), src_obj.get(1..))
                    {
                        for (dst_w, src_w) in dst_payload.iter_mut().zip(src_payload.iter()) {
                            *dst_w = RawWord(src_w.0 ^ mask64);
                        }
                    }
                    let rem = byte_len & 7;
                    if rem != 0
                        && let Some(last) = dst_obj.get_mut(data_words)
                    {
                        last.0 &= (1u64 << (rem * 8)) - 1;
                    }
                    ctx.advance_young_top(top + total_words);
                    return BifRet::ok(BifVal::from_raw_unchecked_call(
                        BIF_RAW,
                        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top),
                    ));
                }
            }
        }
    }
    bif_ws_mask_xor4_slow(ctx, payload_bin, mask_u32)
}

#[inline(never)]
#[cold]
fn bif_ws_mask_xor4_slow<'call>(
    ctx: &mut BifCtx<'call>,
    payload_bin: BifVal<'call>,
    mask_u32: u32,
) -> BifRet<'call> {
    cold_path();
    let Some(mut bytes) = extract_aligned_bytes_in_heap(&ctx.heap, payload_bin.raw) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mask_bytes = mask_u32.to_be_bytes();
    for (i, b) in bytes.iter_mut().enumerate() {
        *b ^= mask_bytes[i & 3];
    }
    BifRet::ok(ctx.binary(&bytes))
}

// ============================================================================
// Static Zero-`dyn` BIF Selectors
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Bif1Id {
    Hd = 0,
    Tl = 1,
    ByteSize = 2,
}

impl Bif1Id {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hd),
            1 => Some(Self::Tl),
            2 => Some(Self::ByteSize),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Bif2Id {
    Element = 0,
    MapGet = 1,
}

impl Bif2Id {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Element),
            1 => Some(Self::MapGet),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Bif3Id {
    BinaryPart = 0,
    MapPut = 1,
}

impl Bif3Id {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::BinaryPart),
            1 => Some(Self::MapPut),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_heap::binary::read_binary;
    use dreamvm_core_word::ATOM_OK;

    #[test]
    fn single_register_bif_ret_and_split_borrow_ws_mask_xor4_roundtrip() {
        let mut owner = RegionOwner::with_capacity(64, 64);
        let mask: u32 = 0x37FA_213D;
        let payload: Vec<u8> = (0..45u8).map(|i| i.wrapping_mul(11) ^ 0xA5).collect();

        let expected_masked: Vec<u8> = payload
            .iter()
            .enumerate()
            .map(|(i, &b)| b ^ mask.to_be_bytes()[i & 3])
            .collect();

        let ((slice_neg_raw, masked_raw, ok_pair), ov) = owner
            .with_bif_ctx(|ctx| {
                let p_bin = ctx.binary(&payload);
                assert_eq!(
                    bif_byte_size(ctx, p_bin).into_result().unwrap().as_small(),
                    Some(45)
                );
                let slice_neg = bif_binary_part(
                    ctx,
                    p_bin,
                    BifVal::small(BIF_RAW, 20),
                    BifVal::small(BIF_RAW, -5),
                )
                .into_result()
                .unwrap();
                assert_eq!(
                    bif_byte_size(ctx, slice_neg)
                        .into_result()
                        .unwrap()
                        .as_small(),
                    Some(5)
                );

                // Mask on `Young`, then unmask on `Young` via `split_young_for_write` (`0` Vec copies)!
                let masked = bif_ws_mask_xor4(ctx, p_bin, mask).into_result().unwrap();
                let unmasked = bif_ws_mask_xor4(ctx, masked, mask).into_result().unwrap();

                let list = ctx.cons(BifVal::small(BIF_RAW, 77), BifVal::small(BIF_RAW, 88));
                assert_eq!(
                    bif_hd(ctx, list).into_result().unwrap().as_small(),
                    Some(77)
                );
                assert_eq!(
                    bif_tl(ctx, list).into_result().unwrap().as_small(),
                    Some(88)
                );
                assert_eq!(
                    bif_hd(ctx, BifVal::nil()).into_result(),
                    Err(BifErr::BadArg)
                );

                let ok_t = bif_ok_tuple(ctx, BifVal::atom(BIF_RAW, ATOM_OK), unmasked)
                    .into_result()
                    .unwrap();
                assert_eq!(
                    bif_element(ctx, BifVal::small(BIF_RAW, 1), ok_t)
                        .into_result()
                        .unwrap()
                        .as_atom(crate::BIF_RAW),
                    Some(ATOM_OK)
                );
                assert_eq!(
                    bif_element(ctx, BifVal::small(BIF_RAW, 2), ok_t)
                        .into_result()
                        .unwrap(),
                    unmasked
                );
                (
                    slice_neg.raw(crate::BIF_RAW),
                    masked.raw(crate::BIF_RAW),
                    ok_t.raw(crate::BIF_RAW),
                )
            })
            .unwrap();
        assert!(ov.is_none());

        owner
            .with_turn_read(slice_neg_raw, |read, bw| {
                assert_eq!(read_binary(read, bw).unwrap().as_slice(), &payload[15..20]);
            })
            .unwrap();
        owner
            .with_turn_read(masked_raw, |read, bw| {
                assert_eq!(
                    read_binary(read, bw).unwrap().as_slice(),
                    expected_masked.as_slice()
                );
            })
            .unwrap();
        owner
            .with_turn_read(ok_pair, |read, tw| {
                assert_eq!(read.tuple_arity(tw), Some(2));
                assert_eq!(
                    read.tuple_element_1based(tw, 1)
                        .and_then(|w| w.raw().as_atom()),
                    Some(ATOM_OK)
                );
                let payload_elem = read.tuple_element_1based(tw, 2).expect("tuple element 2");
                assert_eq!(
                    read_binary(read, payload_elem).unwrap().as_slice(),
                    payload.as_slice()
                );
            })
            .unwrap();
    }

    #[test]
    fn bif_val_small_bounds_roundtrip() {
        assert_eq!(
            BifVal::small(BIF_RAW, SMALL_MIN).as_small(),
            Some(SMALL_MIN)
        );
        assert_eq!(
            BifVal::small(BIF_RAW, SMALL_MAX).as_small(),
            Some(SMALL_MAX)
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "SMALL_MIN..=SMALL_MAX")]
    fn bif_val_small_rejects_above_max_in_debug() {
        let _ = BifVal::small(BIF_RAW, SMALL_MAX + 1);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "SMALL_MIN..=SMALL_MAX")]
    fn bif_val_small_rejects_below_min_in_debug() {
        let _ = BifVal::small(BIF_RAW, SMALL_MIN - 1);
    }
}
