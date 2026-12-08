#![forbid(unsafe_code)]

//! Direct zero-AST `BeamEncode` over `dreamvm-core-word`, `dreamvm-core-heap`,
//! and `dreamvm-core-bif`, with a matching `BeamDecode<'turn>`. Borrowed
//! shapes (`&str`, `&[u8]`) are zero-copy only when the binary's backing is
//! directly borrowable (an off-heap `RefcBin`); inline and shifted binaries
//! are pinned into [`TurnByteScratch`], which allocates pages on first use.
//! Decoding allocates only where the Rust output itself owns memory
//! (`String`, `Vec`, `BigInt`, `OwnedTerm`).
//!
//! Unlike recipe-based intermediate staging, [`BeamEncode`] writes Rust values
//! directly into a concrete monomorphic [`TermSink`]:
//!
//! - [`BifCtxSink`]: writes directly into a live `BifCtx<'call>` young heap (or
//!   `OverflowScratch` when young capacity is full).
//! - [`HeapMutSink`]: writes directly into a `HeapMut` (`RegionOwner`).
//! - [`encode_to_detached_slab`]: materializes values directly into a
//!   self-contained `SPACE_DETACHED` [`DetachedTermSlab`].
//!
//! On the read side, [`BeamDecode`] decodes directly from [`TurnDecoder`]
//! (`TurnRead<'a, 'turn>`) with:
//!
//! - [`CachedAtomKey`] pre-interned atom resolution (without interning untrusted
//!   atoms during decode),
//! - [`FlatMapFieldCache`] 1-slot keys-tuple field-offset inline caching
//!   with automatic `HAMT` fallback for maps larger than 32 keys, and
//! - zero-copy `&'turn [u8]` / `&'turn str` borrows from off-heap `RefcBin`
//!   buffers, with [`TurnByteScratch`] pinning (allocating on first use) for
//!   inline `<= 64`-byte `HeapBin`s, owned literal slices, and sub-binaries
//!   shifted to a bit offset.

use core::cell::{Cell, OnceCell, RefCell};
use core::fmt;
use core::hash::BuildHasher;
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::{BTreeMap, HashMap};
use std::mem::DropGuard;
use std::sync::{Arc, OnceLock};

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifVal};
use dreamvm_core_heap::bigint::{
    from_i64, from_i128, from_sign_and_limbs, from_u64, from_u128, read_bigint_view,
};
use dreamvm_core_heap::binary::{
    BinBytes, MapLookupErr, ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_sub_bin_raw, read_binary,
    read_binary_bytes_any_offset, try_alloc_binary_raw,
};
use dreamvm_core_heap::cold_resources::{
    ColdHandleId, ColdKind, ColdRef, ColdResourceTable, SharedColdResourceTable,
    alloc_cold_handle_in_heap, alloc_untracked_cold_handle_in_heap, decode_cold_handle,
};
use dreamvm_core_heap::compare::{beam_cmp_in_heap, beam_eq_exact_in_heap};
use dreamvm_core_heap::etf_wire::{collect_map_pairs_iter, local_ref_wire_numbers};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_pairs_with_atoms_raw,
    alloc_flatmap_with_descriptor_raw, find_atom_key_fast,
};
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, alloc_hamt_from_pairs, dream_map_hash64, hamt_get, hamt_insert_raw,
    map_get_binary_in_turn,
};
use dreamvm_core_heap::origin_alloc::{Binary, OriginAlloc};
use dreamvm_core_heap::region::{
    BinBacking, HeaderLayout, HeapMut, OffHeapBinTable, ProcWordVec, RegionOwner, TrackedBinBox,
    TurnRead, alloc_tracked_bin_box, compute_flatmap_flags, decode_header_layout,
};
use dreamvm_core_word::erly_bridge::{
    BridgeError, EXT_ID_KIND_PID, EXT_ID_KIND_PORT, EXT_ID_KIND_REF, erly_pid_to_identity,
    erly_port_to_identity, erly_ref_to_identity, external_ref_parts, external_ref_words,
    identity_to_erly_pid, identity_to_erly_port, identity_to_erly_ref, intern_atom_checked,
    raw_word_to_local_pid, raw_word_to_local_port, resolve_erly_atom,
};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, BrandWord,
    CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_HAS_MOD_ID, CLOSURE_FLAG_NATIVE_FUN, CLOSURE_FLAG_WIRE_FUN,
    EMPTY_TUPLE_RAW, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_HAMT_NODE,
    HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE,
    HeaderSubtag, HeaderWord, NATIVE_FUN_WIRE_MAGIC, NodeIdentityTable, NodeSlot, RawWord,
    SMALL_MAX, SMALL_MIN, SPACE_DETACHED, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_HEADER, TAG_MASK,
    TAG_OVERFLOW, TAG_TUPLE, local_ref_from_numbers,
};
use dreamvm_resources::core_resource::{CorePid, CoreResource};
use dreamvm_resources::{ResourceError, ResourceState};
use erly_symbols::{Atom, Pid as ErlyPid, Port as ErlyPort, Ref as ErlyRef};
use num_bigint::{BigInt, Sign};

use crate::types::{ByteList, Bytes};

pub(crate) fn fallback_node_table() -> &'static NodeIdentityTable {
    static FALLBACK_NODES: OnceLock<NodeIdentityTable> = OnceLock::new();
    FALLBACK_NODES.get_or_init(NodeIdentityTable::new)
}

fn default_local_node_atom() -> &'static Atom {
    static NONODE: OnceLock<Atom> = OnceLock::new();
    NONODE.get_or_init(|| Atom::known("nonode@nohost"))
}

const SCRATCH_SMALL_FIRST_SLOTS: usize = 32;
const SCRATCH_LARGE_FIRST_SLOTS: usize = 16;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors produced by [`BeamEncode`] implementations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CoreEncodeError {
    /// Atom exceeds OTP's 255-character limit.
    AtomTooLong,
    /// `f32` or `f64` is `NaN` or infinite.
    NonFiniteFloat,
    /// Container or integer exceeds VM representation bounds.
    SystemLimit,
    /// The sink cannot hold this term, for example a compound value written to
    /// an immediate-only import-argument slot; callers fall back to a
    /// [`DetachedTermSlab`].
    InlineCapacityExceeded,
    /// Encoding a resource handle requires a [`ColdResourceTable`] on the sink.
    MissingResourceTable,
    /// Map construction encountered duplicate keys under exact BEAM equality.
    MapDuplicateKey,
    /// serde could not write the value as JSON, for example a map whose keys are not
    /// strings or numbers.
    JsonEncode,
}

impl fmt::Display for CoreEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AtomTooLong => f.write_str("atom exceeds 255 Unicode scalar values"),
            Self::NonFiniteFloat => f.write_str("BEAM floats must be finite"),
            Self::SystemLimit => f.write_str("term exceeds BEAM system_limit"),
            Self::InlineCapacityExceeded => f.write_str("term does not fit the target sink"),
            Self::MissingResourceTable => {
                f.write_str("encoding a resource requires a ColdResourceTable")
            }
            Self::MapDuplicateKey => f.write_str("duplicate map key"),
            Self::JsonEncode => f.write_str("value cannot be written as JSON"),
        }
    }
}

impl std::error::Error for CoreEncodeError {}

/// Errors produced by [`BeamDecode`] implementations.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CoreDecodeError {
    /// Runtime BEAM term shape did not match the target Rust type.
    WrongType {
        /// Expected BEAM shape description.
        expected: &'static str,
        /// Observed BEAM shape description.
        actual: &'static str,
    },
    /// An Elixir struct carried a missing or different module tag.
    ElixirStructMismatch {
        /// Expected module atom.
        expected: &'static str,
        /// Observed module atom or a description of the invalid tag.
        observed: Box<str>,
    },
    /// Required map field was absent.
    MissingField {
        /// Missing wire key name.
        field: &'static str,
    },
    /// Duplicate map field encountered.
    DuplicateField {
        /// Duplicated wire key name.
        field: &'static str,
    },
    /// Integer value did not fit into the target bounded Rust integer type.
    OutOfRange {
        /// Target Rust integer type name.
        target: &'static str,
    },
    /// Binary bytes were not valid UTF-8 for `&str` / `String`.
    InvalidUtf8,
    /// Binary bytes were not JSON text, or not JSON of the shape the target type expects.
    InvalidJson,
    /// Resource handle was closed, retired, or had a mismatched Rust type.
    Resource(ResourceError),
    /// The decoder has no resource table to look a resource handle up in, so the
    /// handle's own state is unknown.
    MissingResourceTable,
}

impl fmt::Display for CoreDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongType { expected, actual } => {
                write!(f, "expected {expected}, got {actual}")?;
                write_wrong_type_hint(f, expected, actual)
            }
            Self::ElixirStructMismatch { expected, observed } => {
                write!(f, "expected Elixir struct `{expected}`, got {observed}")
            }
            Self::MissingField { field } => write!(f, "missing map field `{field}`"),
            Self::DuplicateField { field } => write!(f, "duplicate map field `{field}`"),
            Self::OutOfRange { target } => write!(f, "integer out of range for `{target}`"),
            Self::InvalidUtf8 => f.write_str("binary is not valid UTF-8"),
            Self::InvalidJson => f.write_str("binary is not JSON of the expected shape"),
            Self::Resource(err) => fmt::Display::fmt(err, f),
            Self::MissingResourceTable => {
                f.write_str("decoding a resource requires a ColdResourceTable")
            }
        }
    }
}

fn write_wrong_type_hint(f: &mut fmt::Formatter<'_>, expected: &str, actual: &str) -> fmt::Result {
    let exp_lower = expected.to_ascii_lowercase();
    let act_lower = actual.to_ascii_lowercase();
    let is_string_target = exp_lower.contains("binary") || exp_lower.contains("utf-8");
    let got_list = act_lower.contains("list");
    if is_string_target && got_list {
        f.write_str(
            " (in Erlang, double-quoted \"hi\" is a charlist [code points] while \
             <<\"hi\">> is a binary; in Elixir, ~c\"hi\" is a charlist and \"hi\" \
             is a binary; decode byte lists as ByteList or Unicode charlists as Vec<u32>)",
        )?;
    }
    let exp_atom = exp_lower.contains("atom");
    let act_binary = act_lower.contains("binary");
    let exp_binary = exp_lower.contains("binary");
    let act_atom = act_lower.contains("atom");
    if exp_atom && act_binary {
        f.write_str(" (expected atom like :ok, got binary <<\"ok\">>)")?;
    } else if exp_binary && act_atom {
        f.write_str(" (expected binary <<\"ok\">>, got atom like :ok)")?;
    }
    Ok(())
}

impl std::error::Error for CoreDecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Resource(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ResourceError> for CoreDecodeError {
    fn from(err: ResourceError) -> Self {
        Self::Resource(err)
    }
}

// ---------------------------------------------------------------------------
// CachedAtomKey & FlatMapFieldCache
// ---------------------------------------------------------------------------

/// Lock-free static atom-index cache for compile-time field and variant names.
///
/// Encoding interns the name once per VM atom table; decoding resolves existing
/// atoms **without** interning untrusted input.
pub struct CachedAtomKey {
    name: &'static str,
    packed: AtomicU64,
}

impl fmt::Debug for CachedAtomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedAtomKey")
            .field("name", &self.name)
            .finish()
    }
}

#[inline(always)]
const fn bootstrap_atom_id(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    match b {
        b"ok" => Some(ATOM_OK),
        b"error" => Some(ATOM_ERROR),
        b"true" => Some(ATOM_TRUE),
        b"false" => Some(ATOM_FALSE),
        b"undefined" => Some(ATOM_UNDEFINED),
        _ => None,
    }
}

impl CachedAtomKey {
    /// Construct an uninitialized cache for static atom literal `name`.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            packed: AtomicU64::new(0),
        }
    }

    /// Return the static atom string.
    #[inline(always)]
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Intern `self.name` into `atoms`, caching `(atoms.table_id(), atom_id)` in a
    /// single tear-free 64-bit atomic word so repeat calls on the same table
    /// resolve in `O(1)` (`1` comparison) without locking or slice
    /// materialization. Bootstrap atoms (`ok`, `error`, `true`, `false`,
    /// `undefined`) resolve directly without the cache, and a table whose id is
    /// `0` or exceeds `u32` resolves through checked lookup without storing an
    /// entry. `_vm_atom_domain` is currently ignored: cache identity is the
    /// atom table id.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::AtomTooLong`] if the atom exceeds 255 Unicode
    /// scalar values or [`CoreEncodeError::SystemLimit`] if the atom table overflows.
    #[inline]
    pub fn intern(&self, atoms: &AtomTable, _vm_atom_domain: u32) -> Result<u32, CoreEncodeError> {
        if let Some(id) = bootstrap_atom_id(self.name) {
            return Ok(id);
        }
        if let Ok(tid32) = u32::try_from(atoms.table_id())
            && tid32 != 0
        {
            let cached = self.packed.load(Ordering::Relaxed);
            let cached_id = cached as u32;
            if (cached >> 32) as u32 == tid32 && cached_id != 0 {
                return Ok(cached_id);
            }
            return self.intern_slow(atoms, tid32);
        }
        let raw = intern_atom_checked(atoms, self.name).map_err(|e| match e {
            BridgeError::AtomTooLong => CoreEncodeError::AtomTooLong,
            _ => CoreEncodeError::SystemLimit,
        })?;
        Ok(raw.as_atom().unwrap_or(0))
    }

    #[inline(never)]
    #[cold]
    fn intern_slow(&self, atoms: &AtomTable, tid32: u32) -> Result<u32, CoreEncodeError> {
        let raw = intern_atom_checked(atoms, self.name).map_err(|e| match e {
            BridgeError::AtomTooLong => CoreEncodeError::AtomTooLong,
            _ => CoreEncodeError::SystemLimit,
        })?;
        let id = raw.as_atom().unwrap_or(0);
        if id != 0 {
            self.packed
                .store((u64::from(tid32) << 32) | u64::from(id), Ordering::Relaxed);
        }
        Ok(id)
    }

    /// Look up `self.name` in `atoms` **without interning** new atoms.
    /// Bootstrap atoms return their predefined ID before any table lookup;
    /// otherwise the fast path is a single 64-bit atomic load that hits only
    /// when the slot is populated for the requested `atoms.table_id()`.
    /// Tables whose id is `0` or exceeds `u32` resolve through the table
    /// without the cache. `_vm_atom_domain` is currently ignored: cache
    /// identity is the atom table id.
    #[inline]
    #[must_use]
    pub fn lookup_existing(&self, atoms: &AtomTable, _vm_atom_domain: u32) -> Option<u32> {
        if let Some(id) = bootstrap_atom_id(self.name) {
            return Some(id);
        }
        if let Ok(tid32) = u32::try_from(atoms.table_id())
            && tid32 != 0
        {
            let cached = self.packed.load(Ordering::Relaxed);
            let cached_id = cached as u32;
            if (cached >> 32) as u32 == tid32 && cached_id != 0 {
                return Some(cached_id);
            }
            return self.lookup_existing_slow(atoms, tid32);
        }
        atoms.lookup(self.name)
    }

    #[inline(never)]
    #[cold]
    fn lookup_existing_slow(&self, atoms: &AtomTable, tid32: u32) -> Option<u32> {
        let found = atoms.lookup(self.name)?;
        self.packed.store(
            (u64::from(tid32) << 32) | u64::from(found),
            Ordering::Relaxed,
        );
        Some(found)
    }
}

/// Lock-free 1-slot keys-tuple field-offset inline cache for decoding Rust
/// structs from BEAM `FlatMap`s / Elixir `%Struct{}` maps without hashing,
/// falling back to `HAMT` lookup when map arity exceeds 32 keys.
pub struct FlatMapFieldCache {
    packed: AtomicU64,
}

impl Default for FlatMapFieldCache {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for FlatMapFieldCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlatMapFieldCache").finish()
    }
}

impl FlatMapFieldCache {
    /// Construct an empty 1-slot field cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            packed: AtomicU64::new(0),
        }
    }

    /// Look up `field_atom` in `map_word`, returning `Err(WrongType)` if
    /// `map_word` is not a BEAM map, `Ok(Some(val))` when present, or `Ok(None)`
    /// when absent.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError::WrongType`] when `map_word` is not a valid map.
    #[inline]
    pub fn get_atom_field<'a, 'turn>(
        &self,
        read: &'a TurnRead<'a, 'turn>,
        map_word: BrandWord<'turn>,
        field_atom: u32,
    ) -> Result<Option<BrandWord<'turn>>, CoreDecodeError> {
        let Some(map) = read.object_slice(map_word.raw(), TAG_BOXED) else {
            return Err(CoreDecodeError::WrongType {
                expected: "map",
                actual: describe_word_kind(read, map_word),
            });
        };
        let Some(&hdr_word) = map.first() else {
            return Err(CoreDecodeError::WrongType {
                expected: "map",
                actual: "invalid boxed pointer",
            });
        };
        let subtag = hdr_word.0 & HDR_SUBTAG_MASK;
        if subtag == HDR_FLATMAP {
            let arity = RawWord::header_payload(hdr_word.0);
            if arity == 0 {
                return Ok(None);
            }
            let Some(&kt) = map.get(1) else {
                return Err(CoreDecodeError::WrongType {
                    expected: "map",
                    actual: "truncated flatmap",
                });
            };
            let Some((&kt_hdr, keys)) = read
                .object_slice(kt, TAG_TUPLE)
                .and_then(<[RawWord]>::split_first)
            else {
                return Err(CoreDecodeError::WrongType {
                    expected: "map",
                    actual: "invalid key tuple",
                });
            };
            if (kt_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return Err(CoreDecodeError::WrongType {
                    expected: "map",
                    actual: "non-key-tuple flatmap",
                });
            }
            debug_assert_eq!(
                RawWord::header_payload(kt_hdr.0),
                arity,
                "flatmap key tuple arity must equal the map arity"
            );
            let target_key = RawWord::atom(field_atom);
            let cached = self.packed.load(Ordering::Relaxed);
            if cached != 0 && (cached >> 16) == (kt.0 & 0xFFFF_FFFF_FFFF) {
                let slot = (cached & 0xFFFF) as usize;
                if slot < arity
                    && keys.get(slot) == Some(&target_key)
                    && let Some(&val) = map.get(2 + slot)
                {
                    return Ok(Some(BrandWord::from_raw_unchecked_brand(val)));
                }
            }
            return self.get_flatmap_slow(map, arity, kt, keys, target_key);
        }
        if subtag == HDR_HAMT_NODE {
            let key = BrandWord::from_raw_unchecked_brand(RawWord::atom(field_atom));
            return Ok(hamt_get(read, None, map_word, key));
        }
        Err(CoreDecodeError::WrongType {
            expected: "map",
            actual: describe_word_kind(read, map_word),
        })
    }

    #[inline(never)]
    #[cold]
    fn get_flatmap_slow<'turn>(
        &self,
        map: &[RawWord],
        arity: usize,
        kt: RawWord,
        keys: &[RawWord],
        target_key: RawWord,
    ) -> Result<Option<BrandWord<'turn>>, CoreDecodeError> {
        const TRUNCATED: CoreDecodeError = CoreDecodeError::WrongType {
            expected: "map",
            actual: "truncated flatmap",
        };
        let keys = keys.get(..arity).ok_or(TRUNCATED)?;
        let Some(slot) = find_atom_key_fast(keys, target_key) else {
            return Ok(None);
        };
        let val = *map.get(2 + slot).ok_or(TRUNCATED)?;
        let new_packed = ((kt.0 & 0xFFFF_FFFF_FFFF) << 16) | ((slot as u64) & 0xFFFF);
        self.packed.store(new_packed, Ordering::Relaxed);
        Ok(Some(BrandWord::from_raw_unchecked_brand(val)))
    }
}

// ---------------------------------------------------------------------------
// TurnByteScratch & TurnDecoder<'turn>
// ---------------------------------------------------------------------------

const SCRATCH_MAX_PAGES: usize = 28;

type ScratchPageSlots<T> = Box<[OnceCell<T>], OriginAlloc<Binary>>;
type ScratchPageDir<T> =
    Box<[OnceCell<ScratchPageSlots<T>>; SCRATCH_MAX_PAGES], OriginAlloc<Binary>>;

/// `O(1)` `!Sync` geometric page directory for [`TurnByteScratch`].
/// Page `k` holds `first_slots << k` slots, so filled slots never move while
/// the directory grows, and lookups index directly with zero linked-list walks
/// and zero atomic synchronization.
struct ScratchPages<T> {
    dir: OnceCell<ScratchPageDir<T>>,
    count: Cell<usize>,
}

impl<T> ScratchPages<T> {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            dir: OnceCell::new(),
            count: Cell::new(0),
        }
    }

    #[inline(always)]
    fn len(&self) -> usize {
        self.count.get()
    }

    #[inline]
    fn next_slot(&self, first_slots: usize) -> &OnceCell<T> {
        let idx = self.count.get();
        self.count.set(idx + 1);
        // Pages before page `k` hold `first_slots * (2^k - 1)` slots in total.
        let page_idx = (idx / first_slots + 1).ilog2() as usize;
        let dir = self.dir.get_or_init(|| {
            Box::new_in(
                [const { OnceCell::new() }; SCRATCH_MAX_PAGES],
                OriginAlloc::new(),
            )
        });
        // The page directory holds `SCRATCH_MAX_PAGES` geometrically growing
        // pages: `first_slots * (2^SCRATCH_MAX_PAGES - 1)` slots in total, so
        // the 64-byte small arena tops out near 512 GiB of pinned payload.
        // Exhausting the directory panics in `TurnByteScratch::pin_inline`;
        // a miss is a framework invariant breach, not an empty-byte condition.
        let page = dir
            .get(page_idx)
            .expect("scratch page index within the page directory")
            .get_or_init(|| {
                let slots = first_slots << page_idx;
                let mut vec = Vec::with_capacity_in(slots, OriginAlloc::new());
                vec.resize_with(slots, OnceCell::new);
                vec.into_boxed_slice()
            });
        page.get(idx - first_slots * ((1usize << page_idx) - 1))
            .expect("slot index within the page extent")
    }
}

const MAX_DECODE_ERR_PATH_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodePathSeg {
    Field(&'static str),
    Index(usize),
}

fn format_decode_path(segs_inner_to_outer: &[DecodePathSeg], truncated: bool) -> String {
    if segs_inner_to_outer.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(segs_inner_to_outer.len() * 8);
    if truncated {
        out.push_str("...");
    }
    for seg in segs_inner_to_outer.iter().rev() {
        match seg {
            DecodePathSeg::Field(name) => {
                out.push('.');
                out.push_str(name);
            }
            DecodePathSeg::Index(idx) => {
                use core::fmt::Write as _;
                let _ = write!(out, "[{idx}]");
            }
        }
    }
    out
}

/// Source-preserving decode failure returned by `EvalError::ResultDecode`,
/// `ImportError::ResultDecode`, and `CallError::DecodeRejected`, retaining the
/// exact detached [`OwnedTerm`] alongside a bounded field/index path (`".items[3].price"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeFailure {
    /// Exact returned BEAM term, preserved so callers can log, inspect, or
    /// fallback-decode without re-running a side-effecting BEAM function.
    pub raw_term: OwnedTerm,
    /// Field/index path from the root value to the failing element
    /// (for example `".items[3].price"`, or `""` when the root value failed).
    /// Decoders retain at most the 16 segments nearest the leaf, prefixing
    /// `...` when outer segments were dropped; retained segment names are
    /// spelled in full, so the formatted string carries no byte bound.
    pub path: String,
    /// Human-readable description of the leaf term that failed to decode
    /// (for example `"atom 'nil'"` or `"integer 42"`).
    pub observed: String,
    /// Underlying codec error.
    pub error: CoreDecodeError,
}

impl DecodeFailure {
    /// Borrow the exact returned [`OwnedTerm`].
    #[inline]
    #[must_use]
    pub const fn raw_term(&self) -> &OwnedTerm {
        &self.raw_term
    }

    /// Consume this failure and take ownership of the returned [`OwnedTerm`].
    #[inline]
    #[must_use]
    pub fn into_raw_term(self) -> OwnedTerm {
        self.raw_term
    }

    /// Field/index path (`".items[3].price"`, or `""` at root). At most the 16
    /// segments nearest the leaf are retained; `...` marks dropped outer segments.
    #[inline]
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Human-readable description of the failing leaf term.
    #[inline]
    #[must_use]
    pub fn observed(&self) -> &str {
        &self.observed
    }

    /// Underlying [`CoreDecodeError`].
    #[inline]
    #[must_use]
    pub const fn error(&self) -> &CoreDecodeError {
        &self.error
    }

    /// Re-decode the preserved [`OwnedTerm`] into an alternate fallback type `T`
    /// without re-running the BEAM call that produced it.
    ///
    /// When the primary decode fails, the original term is still available.
    /// Call `fallback_decode` to try a broader type:
    ///
    /// ```rust,ignore
    /// match node.eval_blocking::<String>("text", "title", (), timeout) {
    ///     Ok(title) => println!("{title}"),
    ///     Err(EvalError::ResultDecode(failure)) => {
    ///         // The function may have returned a Unicode charlist.
    ///         let codepoints = failure.fallback_decode::<Vec<u32>>()?;
    ///         println!("{codepoints:?}");
    ///     }
    ///     Err(error) => return Err(error.into()),
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if `self.raw_term` also fails to decode as `T`.
    pub fn fallback_decode<T>(&self) -> Result<T, CoreDecodeError>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.raw_term.decode::<T>()
    }
}

impl fmt::Display for DecodeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.error {
            CoreDecodeError::WrongType { expected, actual } => {
                let got = if self.observed.is_empty() {
                    actual
                } else {
                    self.observed.as_str()
                };
                if self.path.is_empty() {
                    write!(f, "expected {expected}, got {got}")?;
                } else {
                    write!(f, "expected {expected} at {}, got {got}", self.path)?;
                }
                write_wrong_type_hint(f, expected, actual)
            }
            CoreDecodeError::MissingField { field } => {
                if self.path.is_empty() {
                    write!(f, "missing map field `{field}`")
                } else {
                    write!(f, "missing map field `{field}` at {}", self.path)
                }
            }
            other => {
                if self.path.is_empty() {
                    fmt::Display::fmt(other, f)
                } else {
                    write!(f, "{other} at {}", self.path)
                }
            }
        }
    }
}

impl std::error::Error for DecodeFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Append-only `'turn`-scoped byte scratch arena (`OriginAlloc<Binary>`) used
/// when decoding binary values into borrowed `&'turn [u8]` or `&'turn str`
/// slices whose backing cannot be borrowed directly: inline `<= 64`-byte
/// `HDR_HEAP_BIN`s, owned literal slices, and sub-binaries shifted to a bit
/// offset. Off-heap `RefcBin` values bypass this arena and borrow directly
/// from [`TurnRead::bins`] with zero copies and zero allocations. Pages
/// allocate lazily on first non-empty pin, and error-path tracking adds zero
/// happy-path cost.
pub struct TurnByteScratch {
    small: ScratchPages<[u8; ON_HEAP_BIN_LIMIT]>,
    large: ScratchPages<Box<[u8], OriginAlloc<Binary>>>,
    err_path: RefCell<Vec<DecodePathSeg>>,
    err_truncated: Cell<bool>,
    err_leaf: Cell<Option<RawWord>>,
}

impl Default for TurnByteScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for TurnByteScratch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnByteScratch")
            .field("small_pinned", &self.small.len())
            .field("large_pinned", &self.large.len())
            .finish()
    }
}

impl TurnByteScratch {
    /// Create an empty scratch arena that allocates nothing until first use.
    /// Pages allocate lazily, only when a borrowed decode pins bytes: an
    /// inline `HeapBin` slice, an owned literal slice, or a sub-binary
    /// shifted to a bit offset.
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            small: ScratchPages::new(),
            large: ScratchPages::new(),
            err_path: RefCell::new(Vec::new()),
            err_truncated: Cell::new(false),
            err_leaf: Cell::new(None),
        }
    }

    /// Pin a copy of `bytes` for the lifetime of `&self`.
    pub fn pin_inline(&self, bytes: &[u8]) -> &[u8] {
        self.pin_filled(bytes.len(), |dst| dst.copy_from_slice(bytes))
    }

    /// Pin `len` bytes written by `fill` for the lifetime of `&self`: up to 64 go in the
    /// small page arena, and more get an allocation of their own in the large one.
    fn pin_filled(&self, len: usize, fill: impl FnOnce(&mut [u8])) -> &[u8] {
        if len == 0 {
            return &[];
        }
        if len <= ON_HEAP_BIN_LIMIT {
            let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
            fill(&mut buf[..len]);
            let slot = self.small.next_slot(SCRATCH_SMALL_FIRST_SLOTS);
            return &slot.get_or_init(|| buf)[..len];
        }
        let mut bytes: Vec<u8, OriginAlloc<Binary>> =
            Vec::with_capacity_in(len, OriginAlloc::new());
        bytes.resize(len, 0);
        fill(&mut bytes);
        let slot = self.large.next_slot(SCRATCH_LARGE_FIRST_SLOTS);
        slot.get_or_init(|| bytes.into_boxed_slice())
    }
}

/// Read-only cold resource table reference attached to a [`TurnDecoder`].
#[derive(Clone, Copy, Default)]
pub enum ColdTableRef<'a> {
    /// No resource table attached.
    #[default]
    None,
    /// Exclusive or turn-borrowed [`ColdResourceTable`].
    Borrowed(&'a ColdResourceTable),
    /// Concurrent [`SharedColdResourceTable`].
    Shared(&'a SharedColdResourceTable),
}

/// Copyable zero-AST turn decoder combining [`TurnRead`], [`AtomTable`],
/// [`TurnByteScratch`], and optional [`ColdTableRef`].
#[derive(Clone, Copy)]
pub struct TurnDecoder<'a, 'turn> {
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a AtomTable,
    atoms_arc: Option<&'a Arc<AtomTable>>,
    scratch: &'a TurnByteScratch,
    resources: ColdTableRef<'a>,
    resources_arc: Option<&'a Arc<SharedColdResourceTable>>,
    nodes: Option<&'a NodeIdentityTable>,
    nodes_arc: Option<&'a Arc<NodeIdentityTable>>,
    local_node: Option<&'a Atom>,
    local_creation: u32,
    vm_atom_domain: u32,
}

impl<'a, 'turn> TurnDecoder<'a, 'turn> {
    /// Construct a [`TurnDecoder`] over `read`, `atoms`, and `scratch`.
    #[inline(always)]
    #[must_use]
    pub const fn new(
        read: &'a TurnRead<'a, 'turn>,
        atoms: &'a AtomTable,
        scratch: &'a TurnByteScratch,
    ) -> Self {
        Self {
            read,
            atoms,
            atoms_arc: None,
            scratch,
            resources: ColdTableRef::None,
            resources_arc: None,
            nodes: None,
            nodes_arc: None,
            local_node: None,
            local_creation: 0,
            vm_atom_domain: 0,
        }
    }

    /// Attach VM-owned `Arc` handles so decoded [`OwnedTerm`] values retain full VM table context.
    ///
    /// The retained handles and the decoder's active views (the atom table given
    /// to [`TurnDecoder::new`], and any [`TurnDecoder::with_node_table`] table)
    /// must describe the same VM context; nothing here ties them together.
    #[inline(always)]
    #[must_use]
    pub const fn with_vm_arcs(
        mut self,
        atoms: &'a Arc<AtomTable>,
        resources: Option<&'a Arc<SharedColdResourceTable>>,
        nodes: Option<&'a Arc<NodeIdentityTable>>,
    ) -> Self {
        self.atoms_arc = Some(atoms);
        self.resources_arc = resources;
        self.nodes_arc = nodes;
        self
    }

    /// Attach a [`ColdResourceTable`] for decoding [`CoreResource<T>`].
    #[inline(always)]
    #[must_use]
    pub const fn with_cold_table(mut self, table: &'a ColdResourceTable) -> Self {
        self.resources = ColdTableRef::Borrowed(table);
        self
    }

    /// Attach a [`SharedColdResourceTable`] for decoding [`CoreResource<T>`].
    #[inline(always)]
    #[must_use]
    pub const fn with_shared_cold_table(mut self, table: &'a SharedColdResourceTable) -> Self {
        self.resources = ColdTableRef::Shared(table);
        self
    }

    /// Attach the VM's local node name and creation for decoding local identities.
    #[inline(always)]
    #[must_use]
    pub const fn with_local_node(mut self, local_node: &'a Atom, creation: u32) -> Self {
        self.local_node = Some(local_node);
        self.local_creation = creation;
        self
    }

    /// Attach a [`NodeIdentityTable`] for decoding external identities.
    #[inline(always)]
    #[must_use]
    pub const fn with_node_table(mut self, nodes: &'a NodeIdentityTable) -> Self {
        self.nodes = Some(nodes);
        self
    }

    #[inline(always)]
    fn effective_local_node(&self) -> (&Atom, u32) {
        (
            self.local_node.unwrap_or_else(|| default_local_node_atom()),
            self.local_creation,
        )
    }

    #[inline(always)]
    fn effective_nodes(&self) -> &NodeIdentityTable {
        self.nodes.unwrap_or_else(|| fallback_node_table())
    }

    /// Record a VM atom-table domain ID that [`CachedAtomKey`] methods accept
    /// alongside the atom table. The cache itself keys entries on
    /// `atoms.table_id()`, so the value does not change hit behavior today.
    #[inline(always)]
    #[must_use]
    pub const fn with_vm_atom_domain(mut self, domain: u32) -> Self {
        self.vm_atom_domain = domain;
        self
    }

    /// Return the underlying [`TurnRead`] handle.
    #[inline(always)]
    #[must_use]
    pub const fn read(&self) -> &'a TurnRead<'a, 'turn> {
        self.read
    }

    /// Return the VM [`AtomTable`].
    #[inline(always)]
    #[must_use]
    pub const fn atoms(&self) -> &'a AtomTable {
        self.atoms
    }

    /// Return the `'a` byte scratch arena.
    #[inline(always)]
    #[must_use]
    pub const fn scratch(&self) -> &'a TurnByteScratch {
        self.scratch
    }

    /// The shared cold table this decoder resolves handles through, if any.
    fn shared_cold_table(&self) -> Option<&'a SharedColdResourceTable> {
        match self.resources {
            ColdTableRef::Shared(table) => Some(table),
            _ => self.resources_arc.map(Arc::as_ref),
        }
    }

    /// Return the configured cold resource table view.
    #[inline(always)]
    #[must_use]
    pub const fn resources(&self) -> ColdTableRef<'a> {
        self.resources
    }

    /// Return the configured VM atom-table domain ID (`0` when unset).
    #[inline(always)]
    #[must_use]
    pub const fn vm_atom_domain(&self) -> u32 {
        self.vm_atom_domain
    }

    /// Decode any [`BeamDecode<'a>`] value from `word`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] when `word` cannot be decoded into `T`.
    #[inline(always)]
    pub fn decode<T: BeamDecode<'a>>(&self, word: BrandWord<'turn>) -> Result<T, CoreDecodeError> {
        T::decode_beam(self, word)
    }

    /// Borrow a BEAM binary as `&'a [u8]`: zero-copy when backed by an
    /// off-heap `RefcBin`, or pinned into [`TurnByteScratch`] when backed by an
    /// inline `<= 64`-byte `HDR_HEAP_BIN` or by a sub-binary that starts at a
    /// bit offset.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError::WrongType`] if `word` is not a binary (a
    /// bitstring whose length is a whole number of bytes).
    #[inline]
    pub fn decode_bytes(&self, word: BrandWord<'turn>) -> Result<&'a [u8], CoreDecodeError> {
        let Some(bytes) = BinBytes::in_turn(self.read, word) else {
            return Err(CoreDecodeError::WrongType {
                expected: "binary",
                actual: describe_word_kind(self.read, word),
            });
        };
        Ok(match bytes.borrowed() {
            Some(slice) => slice,
            None => self
                .scratch
                .pin_filled(bytes.len(), |dst| bytes.copy_to(dst)),
        })
    }

    /// Reject `word` unless it is a BEAM map (`HDR_FLATMAP` or `HDR_HAMT_NODE`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError::WrongType`] if `word` is not a BEAM map.
    #[inline]
    pub fn ensure_map(&self, word: BrandWord<'turn>) -> Result<(), CoreDecodeError> {
        ensure_is_map(self.read, word)
    }

    /// Returns the number of entries if this term is a map.
    #[must_use]
    pub fn map_size(&self, word: BrandWord<'turn>) -> Option<usize> {
        dreamvm_core_heap::term_cmp::map_size(self.read, word.raw())
    }

    /// Look up an atom-keyed map field using `atom_key` and `ic`, returning
    /// `Ok(None)` if the atom has never been interned or the key is absent, and
    /// `Err(WrongType)` if `map_word` is not a map.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError::WrongType`] if `map_word` is not a BEAM map.
    #[inline]
    pub fn get_cached_map_field(
        &self,
        map_word: BrandWord<'turn>,
        atom_key: &CachedAtomKey,
        ic: &FlatMapFieldCache,
    ) -> Result<Option<BrandWord<'turn>>, CoreDecodeError> {
        ensure_is_map(self.read, map_word)?;
        let Some(atom_id) = atom_key.lookup_existing(self.atoms, self.vm_atom_domain) else {
            return Ok(None);
        };
        ic.get_atom_field(self.read, map_word, atom_id)
    }

    /// Check the module tag of an Elixir struct.
    ///
    /// # Errors
    ///
    /// Returns an error if the input is not a map or its tag differs.
    #[doc(hidden)]
    pub fn ensure_elixir_struct(
        &self,
        word: BrandWord<'turn>,
        module: &CachedAtomKey,
        ic: &FlatMapFieldCache,
    ) -> Result<(), CoreDecodeError> {
        static STRUCT_KEY: CachedAtomKey = CachedAtomKey::new("__struct__");
        let tag = self.get_cached_map_field(word, &STRUCT_KEY, ic)?;
        if let Some(id) = tag.and_then(BrandWord::as_atom)
            && module.lookup_existing(self.atoms, self.vm_atom_domain) == Some(id)
        {
            return Ok(());
        }
        let observed = match tag {
            None => "a map without __struct__".into(),
            Some(tag) => match tag.as_atom().and_then(|id| self.atoms.resolve(id)) {
                Some(name) => format!("`{name}`").into_boxed_str(),
                None => describe_word_kind(self.read, tag).into(),
            },
        };
        Err(CoreDecodeError::ElixirStructMismatch {
            expected: module.name(),
            observed,
        })
    }

    /// Look up a binary-keyed map field, returning `Ok(None)` when the key is
    /// absent and `Err(WrongType)` when `map_word` is not a map or is corrupt.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError::WrongType`] if `map_word` is not a BEAM map
    /// or is structurally corrupt.
    #[inline]
    pub fn get_binary_map_field(
        &self,
        map_word: BrandWord<'turn>,
        key: &[u8],
    ) -> Result<Option<BrandWord<'turn>>, CoreDecodeError> {
        match map_get_binary_in_turn(self.read, map_word.raw(), key) {
            Ok(Some(raw)) => Ok(Some(BrandWord::from_raw_unchecked_brand(raw))),
            Ok(None) => Ok(None),
            Err(MapLookupErr::NotAMap) => Err(CoreDecodeError::WrongType {
                expected: "map",
                actual: describe_word_kind(self.read, map_word),
            }),
            Err(MapLookupErr::Corrupt) => Err(CoreDecodeError::WrongType {
                expected: "map",
                actual: "corrupt map",
            }),
        }
    }

    /// Clear any recorded error trace on this decoder's scratch arena.
    #[inline]
    pub fn clear_err_trace(&self) {
        if self.scratch.err_leaf.get().is_some() || !self.scratch.err_path.borrow().is_empty() {
            self.scratch.err_path.borrow_mut().clear();
            self.scratch.err_truncated.set(false);
            self.scratch.err_leaf.set(None);
        }
    }

    /// Record a struct/map field decode error while unwinding (`0` happy-path cost).
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn record_field_err(
        &self,
        field: &'static str,
        field_word: BrandWord<'turn>,
        err: CoreDecodeError,
    ) -> CoreDecodeError {
        if self.scratch.err_leaf.get().is_none() {
            self.scratch.err_leaf.set(Some(field_word.raw()));
        }
        let mut path = self.scratch.err_path.borrow_mut();
        if path.len() < MAX_DECODE_ERR_PATH_DEPTH {
            path.push(DecodePathSeg::Field(field));
        } else {
            self.scratch.err_truncated.set(true);
        }
        err
    }

    /// Record a list or tuple element index decode error while unwinding (`0` happy-path cost).
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn record_index_err(
        &self,
        index: usize,
        elem_word: BrandWord<'turn>,
        err: CoreDecodeError,
    ) -> CoreDecodeError {
        if self.scratch.err_leaf.get().is_none() {
            self.scratch.err_leaf.set(Some(elem_word.raw()));
        }
        let mut path = self.scratch.err_path.borrow_mut();
        if path.len() < MAX_DECODE_ERR_PATH_DEPTH {
            path.push(DecodePathSeg::Index(index));
        } else {
            self.scratch.err_truncated.set(true);
        }
        err
    }

    /// Materialize the recorded path and observed leaf description for `root` after an error.
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn take_err_summary(
        &self,
        root: BrandWord<'turn>,
        err: &CoreDecodeError,
    ) -> (String, String) {
        let leaf_raw = self
            .scratch
            .err_leaf
            .replace(None)
            .unwrap_or_else(|| root.raw());
        let truncated = self.scratch.err_truncated.replace(false);
        let path_str = {
            let mut path = self.scratch.err_path.borrow_mut();
            let s = format_decode_path(&path, truncated);
            path.clear();
            s
        };
        let leaf_bw = BrandWord::from_raw_unchecked_brand(leaf_raw);
        let observed = describe_word_detailed(self.read, self.atoms, leaf_bw, err);
        (path_str, observed)
    }
}

#[cold]
fn describe_word_detailed<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a AtomTable,
    word: BrandWord<'turn>,
    err: &CoreDecodeError,
) -> String {
    let raw = word.raw();
    if let Some(atom_id) = raw.as_atom() {
        if let Some(name) = atoms.resolve(atom_id) {
            return format!("atom '{name}'");
        }
        return "atom".to_owned();
    }
    if let Some(s) = raw.as_small() {
        return format!("integer {s}");
    }
    if let CoreDecodeError::WrongType { actual, .. } = err
        && *actual != "atom"
        && *actual != "integer"
    {
        return (*actual).to_owned();
    }
    describe_word_kind(read, word).to_owned()
}

#[inline]
/// Element `index_1based` of the tuple `word`, whose header already admitted its arity: a
/// tuple whose header claims more elements than its storage holds is corrupt, not a panic.
fn tuple_element<'turn>(
    read: &TurnRead<'_, 'turn>,
    word: BrandWord<'turn>,
    index_1based: usize,
) -> Result<BrandWord<'turn>, CoreDecodeError> {
    read.tuple_element_1based(word, index_1based)
        .ok_or(CoreDecodeError::WrongType {
            expected: "tuple element",
            actual: "truncated tuple",
        })
}

/// The `(key, value)` pairs of a map, or the shape error for a map whose storage cannot be
/// walked: an unreadable map is not an empty one.
pub(crate) fn checked_map_pairs(
    read: &TurnRead<'_, '_>,
    map: RawWord,
) -> Result<Vec<(RawWord, RawWord)>, CoreDecodeError> {
    collect_map_pairs_iter(&read.objects(), map).ok_or(CoreDecodeError::WrongType {
        expected: "map",
        actual: "corrupt map storage",
    })
}

/// The pointer tag of a term that has an object, wherever the object lives. `None` for an
/// immediate.
#[inline(always)]
fn pointer_tag(w: RawWord) -> Option<u64> {
    if w.is_direct_ptr() {
        Some(w.tag())
    } else {
        w.as_overflow_ref().map(|(tag, _)| tag)
    }
}

pub(crate) fn ensure_is_map<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Result<(), CoreDecodeError> {
    if let Some([hdr, ..]) = read.object_slice(word.raw(), TAG_BOXED)
        && matches!(hdr.0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)
    {
        return Ok(());
    }
    Err(CoreDecodeError::WrongType {
        expected: "map",
        actual: describe_word_kind(read, word),
    })
}

fn describe_word_kind<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> &'static str {
    let raw = word.raw();
    if raw.as_small().is_some() {
        return "integer";
    }
    if raw.as_atom().is_some() {
        return "atom";
    }
    if raw.is_nil() {
        return "empty list";
    }
    let tag = pointer_tag(raw);
    if raw.0 == EMPTY_TUPLE_RAW || tag == Some(TAG_TUPLE) {
        return "tuple";
    }
    if tag == Some(TAG_CONS) {
        return "list";
    }
    if raw.as_pid().is_some() {
        return "pid";
    }
    if raw.as_port().is_some() {
        return "port";
    }
    if let Some([hdr, ..]) = read.object_slice(raw, TAG_BOXED) {
        match hdr.0 & HDR_SUBTAG_MASK {
            HDR_FLATMAP | HDR_HAMT_NODE => return "map",
            HDR_LOCAL_REF | HDR_COLD_HANDLE => return "reference",
            HDR_EXTERNAL_ID => return "external identity",
            HDR_CLOSURE => return "fun",
            HDR_NATIVE_REC => return "record",
            _ => {}
        }
    }
    if read.as_float(word).is_some() {
        return "float";
    }
    if read_bigint_view(read, word).is_some() {
        return "integer";
    }
    if read_binary(read, word).is_some() {
        return "binary";
    }
    "other term"
}

// ---------------------------------------------------------------------------
// TermSink & Concrete Monomorphic Sinks (`BifCtxSink`, `HeapMutSink`, `DetachedTermSlab`)
// ---------------------------------------------------------------------------

/// Mutable cold resource table target attached to a [`TermSink`].
pub enum ColdTableMut<'a> {
    /// No resource table configured.
    None,
    /// Exclusive `&mut ColdResourceTable`.
    Exclusive(&'a mut ColdResourceTable),
    /// Concurrent `&SharedColdResourceTable`.
    Shared(&'a SharedColdResourceTable),
}

/// Zero-`dyn` destination sink for [`BeamEncode`] writers.
pub trait TermSink {
    /// Borrow the target VM [`AtomTable`].
    fn atoms(&self) -> &AtomTable;

    /// Optional VM atom-table domain ID (`0` when unset).
    #[inline(always)]
    fn vm_atom_domain(&self) -> u32 {
        0
    }

    /// Local node name for identity encoding (`"nonode@nohost"` by default).
    #[inline(always)]
    fn local_node_str(&self) -> &str {
        "nonode@nohost"
    }

    /// Local node creation for identity encoding (`0` by default).
    #[inline(always)]
    fn local_creation(&self) -> u32 {
        0
    }

    /// Node identity table for encoding remote `Pid` / `Port` / `Ref` values.
    #[inline(always)]
    fn node_table(&self) -> &NodeIdentityTable {
        fallback_node_table()
    }

    /// Borrow the sink's attached [`SharedColdResourceTable`], if any.
    #[inline(always)]
    fn shared_cold_table(&self) -> Option<&SharedColdResourceTable> {
        None
    }

    /// Whether this detached sink refuses to demote a resource to a plain reference.
    #[doc(hidden)]
    fn rejects_detached_resources(&self) -> bool {
        false
    }

    /// Identity of the sink's attached [`SharedColdResourceTable`], if any.
    #[inline(always)]
    fn shared_cold_table_id(&self) -> Option<usize> {
        self.shared_cold_table()
            .map(SharedColdResourceTable::table_id)
    }

    /// Allocate a `TAG_BOXED` multi-word sequence (such as `HDR_LOCAL_REF` or `HDR_EXTERNAL_ID`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_boxed_words(&mut self, words: &[RawWord]) -> Result<RawWord, CoreEncodeError>;

    /// Materialize a pre-encoded [`DetachedTermSlab`] into this sink.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if the sink cannot materialize detached slabs.
    fn write_detached_slab(
        &mut self,
        _slab: &DetachedTermSlab,
    ) -> Result<RawWord, CoreEncodeError> {
        Err(CoreEncodeError::InlineCapacityExceeded)
    }

    /// Intern a compile-time [`CachedAtomKey`] into an immediate atom [`RawWord`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if atom interning fails.
    #[inline]
    fn intern_cached_atom(&mut self, key: &CachedAtomKey) -> Result<RawWord, CoreEncodeError> {
        let id = key.intern(self.atoms(), self.vm_atom_domain())?;
        Ok(RawWord::atom(id))
    }

    /// Intern a dynamic atom string after validating OTP's 255-character limit.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::AtomTooLong`] if `name` exceeds 255 characters,
    /// or [`CoreEncodeError::SystemLimit`] if the checked interning fails for any
    /// other reason (such as atom-table overflow).
    #[inline]
    fn intern_atom_str(&mut self, name: &str) -> Result<RawWord, CoreEncodeError> {
        intern_atom_checked(self.atoms(), name).map_err(|e| match e {
            BridgeError::AtomTooLong => CoreEncodeError::AtomTooLong,
            _ => CoreEncodeError::SystemLimit,
        })
    }

    /// Pass through an already-constructed immediate [`RawWord`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if the sink rejects immediate values.
    #[inline(always)]
    fn write_immediate(&mut self, raw: RawWord) -> Result<RawWord, CoreEncodeError> {
        Ok(raw)
    }

    /// Encode a signed 64-bit integer (`Small` when in `i61`, else `HDR_BIG_INT`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_i64(&mut self, val: i64) -> Result<RawWord, CoreEncodeError>;

    /// Encode an unsigned 64-bit integer (`Small` when `<= SMALL_MAX`, else `HDR_BIG_INT`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_u64(&mut self, val: u64) -> Result<RawWord, CoreEncodeError>;

    /// Encode a signed 128-bit integer.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_i128(&mut self, val: i128) -> Result<RawWord, CoreEncodeError>;

    /// Encode an unsigned 128-bit integer.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_u128(&mut self, val: u128) -> Result<RawWord, CoreEncodeError>;

    /// Encode an arbitrary-precision [`BigInt`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity or limb limits are exceeded.
    fn write_bigint(&mut self, val: &BigInt) -> Result<RawWord, CoreEncodeError>;

    /// Encode a finite IEEE-754 `f64`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::NonFiniteFloat`] if `val` is `NaN` or infinite,
    /// or [`CoreEncodeError::InlineCapacityExceeded`] if the sink cannot hold a float.
    fn write_f64(&mut self, val: f64) -> Result<RawWord, CoreEncodeError>;

    /// Encode a byte-aligned BEAM binary (`HeapBin` `<= 64 B` or `RefcBin` `> 64 B`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_binary(&mut self, bytes: &[u8]) -> Result<RawWord, CoreEncodeError>;

    /// Allocate a 2-word cons cell `[head | tail]`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_cons(&mut self, head: RawWord, tail: RawWord) -> Result<RawWord, CoreEncodeError>;

    /// Allocate an `N`-element tuple (`EmptyTuple` immediate when `elems.is_empty()`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_tuple(&mut self, elems: &[RawWord]) -> Result<RawWord, CoreEncodeError>;

    /// Allocate a BEAM map (`FlatMap` up to 32 keys, `HAMT` for `>= 33` keys),
    /// rejecting duplicate keys under exact equality (`=:=`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::MapDuplicateKey`] on duplicate keys or
    /// [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_map_pairs(&mut self, pairs: &[(RawWord, RawWord)])
    -> Result<RawWord, CoreEncodeError>;

    /// Register a cold resource handle and write its 2-word `HDR_COLD_HANDLE` box.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::MissingResourceTable`] if no cold table is attached.
    fn write_cold_resource(
        &mut self,
        alloc_excl: impl FnOnce(&mut ColdResourceTable) -> ColdHandleId,
        alloc_shared: impl FnOnce(&SharedColdResourceTable) -> ColdRef,
    ) -> Result<RawWord, CoreEncodeError>;

    /// Encode a bit-level BEAM bitstring (`bits_in_last_byte` in `1..=8`, or `0` when `bytes` is empty).
    ///
    /// The default implementation writes only whole-byte payloads; a partial
    /// final byte reports [`CoreEncodeError::InlineCapacityExceeded`], and a sink
    /// that can hold bitstrings overrides this.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::SystemLimit`] if `bits_in_last_byte` is outside
    /// that domain, or another [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_bitstring(
        &mut self,
        bytes: &[u8],
        bits_in_last_byte: u8,
    ) -> Result<RawWord, CoreEncodeError> {
        if bytes.is_empty() {
            return if bits_in_last_byte == 0 {
                self.write_binary(&[])
            } else {
                Err(CoreEncodeError::SystemLimit)
            };
        }
        match bits_in_last_byte {
            8 => self.write_binary(bytes),
            1..=7 => Err(CoreEncodeError::InlineCapacityExceeded),
            _ => Err(CoreEncodeError::SystemLimit),
        }
    }

    /// Encode an external `fun M:F/A` reference (`CLOSURE_FLAG_EXT_FUN`).
    ///
    /// The default implementation does not support export funs and always
    /// returns [`CoreEncodeError::InlineCapacityExceeded`]; a sink that can hold
    /// them overrides this.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_export_fun(
        &mut self,
        _module: u32,
        _function: u32,
        _arity: u8,
    ) -> Result<RawWord, CoreEncodeError> {
        Err(CoreEncodeError::InlineCapacityExceeded)
    }

    /// Encode a wire `NEW_FUN_EXT` closure (`CLOSURE_FLAG_WIRE_FUN` / `CLOSURE_FLAG_NATIVE_FUN`).
    ///
    /// The default implementation does not support wire funs and always returns
    /// [`CoreEncodeError::InlineCapacityExceeded`]; a sink that can hold
    /// closures overrides this.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if sink capacity is exceeded.
    #[allow(clippy::too_many_arguments)]
    fn write_wire_fun(
        &mut self,
        _module: u32,
        _index: u32,
        _arity: u8,
        _old_index: i32,
        _old_uniq: i32,
        _uniq: &[u8; 16],
        _creator_pid: RawWord,
        _free_vars: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        Err(CoreEncodeError::InlineCapacityExceeded)
    }

    /// Encode an OTP 29 native record (`HDR_NATIVE_REC`) whose `field_atoms[i]`
    /// names `vals[i]`.
    ///
    /// The default implementation does not support native records: it validates
    /// the length contract and then returns
    /// [`CoreEncodeError::InlineCapacityExceeded`]; a sink that can hold them
    /// overrides this.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError::SystemLimit`] if `field_atoms` and `vals` differ
    /// in length, or another [`CoreEncodeError`] if sink capacity is exceeded.
    fn write_native_record(
        &mut self,
        _module: u32,
        _name: u32,
        _is_exported: bool,
        field_atoms: &[u32],
        vals: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        if field_atoms.len() != vals.len() {
            return Err(CoreEncodeError::SystemLimit);
        }
        Err(CoreEncodeError::InlineCapacityExceeded)
    }
}

fn write_bitstring_in_heap(
    heap: &mut HeapMut<'_>,
    bytes: &[u8],
    bits_in_last_byte: u8,
) -> Result<RawWord, CoreEncodeError> {
    if bytes.is_empty() {
        return if bits_in_last_byte == 0 {
            try_alloc_binary_raw(heap, &[]).map_err(|_| CoreEncodeError::SystemLimit)
        } else {
            Err(CoreEncodeError::SystemLimit)
        };
    }
    if bits_in_last_byte == 0 || bits_in_last_byte > 8 {
        return Err(CoreEncodeError::SystemLimit);
    }
    if bits_in_last_byte == 8 {
        return try_alloc_binary_raw(heap, bytes).map_err(|_| CoreEncodeError::SystemLimit);
    }
    let mut masked = bytes.to_vec();
    if let Some(last) = masked.last_mut() {
        *last &= 0xFFu8 << (8 - bits_in_last_byte);
    }
    let orig = try_alloc_binary_raw(heap, &masked).map_err(|_| CoreEncodeError::SystemLimit)?;
    alloc_sub_bin_raw(heap, bits_in_last_byte, 0, orig, 0, bytes.len() - 1)
        .map_err(|_| CoreEncodeError::SystemLimit)
}

#[allow(clippy::too_many_arguments)]
fn write_wire_fun_in_heap(
    heap: &mut HeapMut<'_>,
    module: u32,
    index: u32,
    arity: u8,
    old_index: i32,
    old_uniq: i32,
    uniq: &[u8; 16],
    creator_pid: RawWord,
    free_vars: &[RawWord],
) -> RawWord {
    if uniq == &NATIVE_FUN_WIRE_MAGIC && free_vars.len() == 1 {
        let packed = (u64::from(module) << 32) | u64::from(arity);
        return heap.alloc_closure(CLOSURE_FLAG_NATIVE_FUN, packed, free_vars);
    }
    let uniq_bin = alloc_binary_raw(heap, uniq);
    let packed = (u64::from(index) << 32) | u64::from(module);
    let meta0 = RawWord::small((i64::from(arity) << 32) | i64::from(old_index as u32));
    let meta1 = RawWord::small(i64::from(old_uniq));
    let mut payload = Vec::with_capacity(4 + free_vars.len());
    payload.push(meta0);
    payload.push(meta1);
    payload.push(uniq_bin);
    payload.push(creator_pid);
    payload.extend_from_slice(free_vars);
    heap.alloc_closure(CLOSURE_FLAG_WIRE_FUN, packed, &payload)
}

fn write_native_record_in_heap(
    heap: &mut HeapMut<'_>,
    module: u32,
    name: u32,
    is_exported: bool,
    field_atoms: &[u32],
    vals: &[RawWord],
) -> Result<RawWord, CoreEncodeError> {
    if field_atoms.len() != vals.len() {
        return Err(CoreEncodeError::SystemLimit);
    }
    let keys: Vec<RawWord> = field_atoms.iter().map(|&a| RawWord::atom(a)).collect();
    let kt_word = alloc_flatmap_keys(heap, &keys);
    let packed = (u64::from(module) << 32) | u64::from(name);
    let any_ov = (kt_word.0 & TAG_MASK) == TAG_OVERFLOW
        || vals.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let need = 3 + vals.len();
    let top = heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(need)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::native_rec_header(vals.len(), is_exported);
        dst[1] = RawWord(packed);
        dst[2] = kt_word;
        if let Some(p) = dst.get_mut(3..) {
            p.copy_from_slice(vals);
        }
        heap.young_top = end;
        Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top))
    } else {
        let ov = heap.overflow_mut();
        let idx = ov.words.len();
        ov.words
            .push(RawWord::native_rec_header(vals.len(), is_exported));
        ov.words.push(RawWord(packed));
        ov.words.push(kt_word);
        ov.words.extend_from_slice(vals);
        Ok(RawWord::overflow_ref(TAG_BOXED, idx))
    }
}

fn write_map_pairs_in_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    pairs: &[(RawWord, RawWord)],
) -> Result<RawWord, CoreEncodeError> {
    let n = pairs.len();
    if n == 0 {
        return alloc_flatmap_with_descriptor_raw(
            heap,
            compute_flatmap_flags(&[]),
            RawWord::EMPTY_TUPLE,
            &[],
        )
        .map_err(|_| CoreEncodeError::SystemLimit);
    }
    let atoms_opt = Some(atoms);
    if n <= MAX_FLATMAP_ARITY {
        let mut buf = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
        let slice = &mut buf[..n];
        slice.copy_from_slice(pairs);
        if n > 1 {
            if slice.iter().all(|(k, _)| k.is_atom()) {
                slice.sort_unstable_by_key(|(k, _)| k.0);
                if slice
                    .array_windows::<2>()
                    .any(|[(a, _), (b, _)]| a.0 == b.0)
                {
                    return Err(CoreEncodeError::MapDuplicateKey);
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
                    return Err(CoreEncodeError::MapDuplicateKey);
                }
            } else {
                slice.sort_by(|(a, _), (b, _)| beam_cmp_in_heap(heap, atoms_opt, *a, *b, true));
                // Only `=:=` keys tie in term order, so a repeated key sits next to its copy.
                if slice
                    .array_windows::<2>()
                    .any(|[(a, _), (b, _)]| beam_eq_exact_in_heap(heap, atoms_opt, *a, *b))
                {
                    return Err(CoreEncodeError::MapDuplicateKey);
                }
            }
        }
        let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
        let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
        for (i, &(k, v)) in slice.iter().enumerate() {
            keys[i] = k;
            vals[i] = v;
        }
        let flags = compute_flatmap_flags(&keys[..n]);
        let kt_word = alloc_flatmap_keys(heap, &keys[..n]);
        return alloc_flatmap_with_descriptor_raw(heap, flags, kt_word, &vals[..n])
            .map_err(|_| CoreEncodeError::SystemLimit);
    }

    // `O(N)` expected duplicate rejection using exact map hashes before bulk HAMT build.
    let funs = atoms.fun_table();
    let mut seen: HashMap<u64, usize> = HashMap::with_capacity(n);
    let mut collisions: Vec<(u64, usize)> = Vec::new();
    for (idx, &(k, _)) in pairs.iter().enumerate() {
        let h = dream_map_hash64(heap, k, funs);
        if let Some(&first_idx) = seen.get(&h) {
            if beam_eq_exact_in_heap(heap, atoms_opt, pairs[first_idx].0, k) {
                return Err(CoreEncodeError::MapDuplicateKey);
            }
            for &(ch, cidx) in &collisions {
                if ch == h && beam_eq_exact_in_heap(heap, atoms_opt, pairs[cidx].0, k) {
                    return Err(CoreEncodeError::MapDuplicateKey);
                }
            }
            collisions.push((h, idx));
        } else {
            seen.insert(h, idx);
        }
    }
    Ok(alloc_hamt_from_pairs(heap, atoms_opt, pairs))
}

fn write_bigint_in_heap(heap: &mut HeapMut<'_>, val: &BigInt) -> RawWord {
    if let Ok(i) = i64::try_from(val)
        && (SMALL_MIN..=SMALL_MAX).contains(&i)
    {
        return RawWord::small(i);
    }
    let (sign, limbs) = val.to_u64_digits();
    match sign {
        Sign::NoSign => RawWord::small(0),
        Sign::Plus => from_sign_and_limbs(heap, false, &limbs),
        Sign::Minus => from_sign_and_limbs(heap, true, &limbs),
    }
}

/// Direct [`TermSink`] writing into a `HeapMut` (`RegionOwner`).
pub struct HeapMutSink<'a, 'h> {
    heap: &'a mut HeapMut<'h>,
    atoms: &'a AtomTable,
    resources: ColdTableMut<'a>,
    nodes: Option<&'a NodeIdentityTable>,
    local_node: Option<&'a str>,
    local_creation: u32,
    vm_atom_domain: u32,
    reject_resources: bool,
}

impl<'a, 'h> HeapMutSink<'a, 'h> {
    /// Create a sink targeting `heap` and `atoms`.
    #[inline(always)]
    #[must_use]
    pub fn new(heap: &'a mut HeapMut<'h>, atoms: &'a AtomTable) -> Self {
        Self {
            heap,
            atoms,
            resources: ColdTableMut::None,
            nodes: None,
            local_node: None,
            local_creation: 0,
            vm_atom_domain: 0,
            reject_resources: false,
        }
    }

    /// Attach an exclusive [`ColdResourceTable`].
    #[inline(always)]
    #[must_use]
    pub fn with_cold_table(mut self, table: &'a mut ColdResourceTable) -> Self {
        self.resources = ColdTableMut::Exclusive(table);
        self
    }

    /// Attach a [`SharedColdResourceTable`].
    #[inline(always)]
    #[must_use]
    pub fn with_shared_cold_table(mut self, table: &'a SharedColdResourceTable) -> Self {
        self.resources = ColdTableMut::Shared(table);
        self
    }

    /// Attach the VM's local node name and creation.
    #[inline(always)]
    #[must_use]
    pub fn with_local_node(mut self, local_node: &'a str, creation: u32) -> Self {
        self.local_node = Some(local_node);
        self.local_creation = creation;
        self
    }

    /// Attach a [`NodeIdentityTable`].
    #[inline(always)]
    #[must_use]
    pub fn with_node_table(mut self, nodes: &'a NodeIdentityTable) -> Self {
        self.nodes = Some(nodes);
        self
    }

    /// Record a VM atom-table domain ID passed to [`CachedAtomKey`] calls
    /// (`0` when unset). The cache itself keys entries on the atom table id.
    #[inline(always)]
    #[must_use]
    pub fn with_vm_atom_domain(mut self, domain: u32) -> Self {
        self.vm_atom_domain = domain;
        self
    }
}

fn alloc_boxed_words_in_heap(heap: &mut HeapMut<'_>, words: &[RawWord]) -> RawWord {
    let any_ov = words.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let top = heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(words.len())
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst.copy_from_slice(words);
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(words);
    RawWord::overflow_ref(TAG_BOXED, idx)
}

impl TermSink for HeapMutSink<'_, '_> {
    #[inline(always)]
    fn atoms(&self) -> &AtomTable {
        self.atoms
    }

    #[inline(always)]
    fn vm_atom_domain(&self) -> u32 {
        self.vm_atom_domain
    }

    #[inline(always)]
    fn local_node_str(&self) -> &str {
        self.local_node.unwrap_or("nonode@nohost")
    }

    #[inline(always)]
    fn local_creation(&self) -> u32 {
        self.local_creation
    }

    #[inline(always)]
    fn node_table(&self) -> &NodeIdentityTable {
        self.nodes.unwrap_or_else(|| fallback_node_table())
    }

    #[inline(always)]
    fn shared_cold_table(&self) -> Option<&SharedColdResourceTable> {
        match self.resources {
            ColdTableMut::Shared(table) => Some(table),
            ColdTableMut::Exclusive(_) | ColdTableMut::None => None,
        }
    }

    #[inline]
    fn write_boxed_words(&mut self, words: &[RawWord]) -> Result<RawWord, CoreEncodeError> {
        Ok(alloc_boxed_words_in_heap(self.heap, words))
    }

    #[inline]
    fn rejects_detached_resources(&self) -> bool {
        self.reject_resources
    }

    fn write_detached_slab(&mut self, slab: &DetachedTermSlab) -> Result<RawWord, CoreEncodeError> {
        if self.reject_resources && slab_has_resources(slab) {
            return Err(CoreEncodeError::MissingResourceTable);
        }
        copy_detached_slab_into_heap(slab, self.heap)
    }

    #[inline(always)]
    fn write_i64(&mut self, val: i64) -> Result<RawWord, CoreEncodeError> {
        if (SMALL_MIN..=SMALL_MAX).contains(&val) {
            Ok(RawWord::small(val))
        } else {
            Ok(from_i64(self.heap, val))
        }
    }

    #[inline(always)]
    fn write_u64(&mut self, val: u64) -> Result<RawWord, CoreEncodeError> {
        if val <= SMALL_MAX as u64 {
            Ok(RawWord::small(val as i64))
        } else {
            Ok(from_u64(self.heap, val))
        }
    }

    #[inline]
    fn write_i128(&mut self, val: i128) -> Result<RawWord, CoreEncodeError> {
        Ok(from_i128(self.heap, val))
    }

    #[inline]
    fn write_u128(&mut self, val: u128) -> Result<RawWord, CoreEncodeError> {
        Ok(from_u128(self.heap, val))
    }

    #[inline]
    fn write_bigint(&mut self, val: &BigInt) -> Result<RawWord, CoreEncodeError> {
        Ok(write_bigint_in_heap(self.heap, val))
    }

    #[inline]
    fn write_f64(&mut self, val: f64) -> Result<RawWord, CoreEncodeError> {
        if !val.is_finite() {
            return Err(CoreEncodeError::NonFiniteFloat);
        }
        Ok(self.heap.alloc_float(val))
    }

    #[inline]
    fn write_binary(&mut self, bytes: &[u8]) -> Result<RawWord, CoreEncodeError> {
        let _quota_res = if dreamvm_core_heap::quota::has_active_isolate_quota() {
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            if bytes.len() > ON_HEAP_BIN_LIMIT {
                let Some(res) = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.try_reserve_binary_bytes(bytes.len())
                })
                .flatten() else {
                    return Err(CoreEncodeError::SystemLimit);
                };
                Some(res)
            } else {
                let extra = (1 + bytes.len().div_ceil(8)) * core::mem::size_of::<RawWord>();
                let free = self
                    .heap
                    .young
                    .len()
                    .saturating_sub(self.heap.young_top)
                    .saturating_mul(core::mem::size_of::<RawWord>());
                let need = extra.saturating_sub(free);
                if need > 0 {
                    let Some(res) = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.try_reserve_total_bytes(need)
                    })
                    .flatten() else {
                        return Err(CoreEncodeError::SystemLimit);
                    };
                    Some(res)
                } else {
                    None
                }
            }
        } else {
            None
        };
        Ok(alloc_binary_raw(self.heap, bytes))
    }

    #[inline(always)]
    fn write_cons(&mut self, head: RawWord, tail: RawWord) -> Result<RawWord, CoreEncodeError> {
        Ok(self.heap.alloc_cons(head, tail))
    }

    #[inline]
    fn write_tuple(&mut self, elems: &[RawWord]) -> Result<RawWord, CoreEncodeError> {
        if elems.is_empty() {
            return Ok(RawWord::EMPTY_TUPLE);
        }
        Ok(self.heap.alloc_tuple(elems))
    }

    #[inline]
    fn write_map_pairs(
        &mut self,
        pairs: &[(RawWord, RawWord)],
    ) -> Result<RawWord, CoreEncodeError> {
        write_map_pairs_in_heap(self.heap, self.atoms, pairs)
    }

    fn write_cold_resource(
        &mut self,
        alloc_excl: impl FnOnce(&mut ColdResourceTable) -> ColdHandleId,
        alloc_shared: impl FnOnce(&SharedColdResourceTable) -> ColdRef,
    ) -> Result<RawWord, CoreEncodeError> {
        match &mut self.resources {
            ColdTableMut::Exclusive(tbl) => {
                let id = alloc_excl(tbl);
                Ok(alloc_untracked_cold_handle_in_heap(self.heap, id))
            }
            ColdTableMut::Shared(tbl) => {
                Ok(alloc_cold_handle_in_heap(self.heap, &alloc_shared(tbl)))
            }
            ColdTableMut::None => Err(CoreEncodeError::MissingResourceTable),
        }
    }

    #[inline]
    fn write_bitstring(
        &mut self,
        bytes: &[u8],
        bits_in_last_byte: u8,
    ) -> Result<RawWord, CoreEncodeError> {
        write_bitstring_in_heap(self.heap, bytes, bits_in_last_byte)
    }

    #[inline]
    fn write_export_fun(
        &mut self,
        module: u32,
        function: u32,
        arity: u8,
    ) -> Result<RawWord, CoreEncodeError> {
        let packed = (u64::from(module) << 32) | u64::from(function);
        Ok(self.heap.alloc_closure(
            CLOSURE_FLAG_EXT_FUN,
            packed,
            &[RawWord::small(i64::from(arity))],
        ))
    }

    #[inline]
    fn write_wire_fun(
        &mut self,
        module: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: i32,
        uniq: &[u8; 16],
        creator_pid: RawWord,
        free_vars: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        Ok(write_wire_fun_in_heap(
            self.heap,
            module,
            index,
            arity,
            old_index,
            old_uniq,
            uniq,
            creator_pid,
            free_vars,
        ))
    }

    #[inline]
    fn write_native_record(
        &mut self,
        module: u32,
        name: u32,
        is_exported: bool,
        field_atoms: &[u32],
        vals: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        write_native_record_in_heap(self.heap, module, name, is_exported, field_atoms, vals)
    }
}

/// Direct [`TermSink`] writing into a live `BifCtx<'call>` young heap.
pub struct BifCtxSink<'a, 'call> {
    ctx: &'a mut BifCtx<'call>,
    atoms: &'a AtomTable,
    resources: ColdTableMut<'a>,
    nodes: Option<&'a NodeIdentityTable>,
    local_node: Option<&'a str>,
    local_creation: u32,
    vm_atom_domain: u32,
}

impl<'a, 'call> BifCtxSink<'a, 'call> {
    /// Create a sink writing directly into `ctx` (`SPACE_YOUNG` / `OverflowScratch`).
    #[inline(always)]
    #[must_use]
    pub fn new(ctx: &'a mut BifCtx<'call>, atoms: &'a AtomTable) -> Self {
        Self {
            ctx,
            atoms,
            resources: ColdTableMut::None,
            nodes: None,
            local_node: None,
            local_creation: 0,
            vm_atom_domain: 0,
        }
    }

    /// Attach an exclusive [`ColdResourceTable`].
    #[inline(always)]
    #[must_use]
    pub fn with_cold_table(mut self, table: &'a mut ColdResourceTable) -> Self {
        self.resources = ColdTableMut::Exclusive(table);
        self
    }

    /// Attach a [`SharedColdResourceTable`].
    #[inline(always)]
    #[must_use]
    pub fn with_shared_cold_table(mut self, table: &'a SharedColdResourceTable) -> Self {
        self.resources = ColdTableMut::Shared(table);
        self
    }

    /// Attach the VM's local node name and creation.
    #[inline(always)]
    #[must_use]
    pub fn with_local_node(mut self, local_node: &'a str, creation: u32) -> Self {
        self.local_node = Some(local_node);
        self.local_creation = creation;
        self
    }

    /// Attach a [`NodeIdentityTable`].
    #[inline(always)]
    #[must_use]
    pub fn with_node_table(mut self, nodes: &'a NodeIdentityTable) -> Self {
        self.nodes = Some(nodes);
        self
    }

    /// Encode `value` directly into `self.ctx` and return a branded [`BifVal<'call>`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if encoding `value` fails.
    #[inline]
    pub fn encode_val<T: BeamEncode>(
        &mut self,
        value: &T,
    ) -> Result<BifVal<'call>, CoreEncodeError> {
        let raw = value.encode_beam(self)?;
        Ok(BifVal::from_raw_unchecked_call(BIF_RAW, raw))
    }
}

impl TermSink for BifCtxSink<'_, '_> {
    #[inline(always)]
    fn atoms(&self) -> &AtomTable {
        self.atoms
    }

    #[inline(always)]
    fn vm_atom_domain(&self) -> u32 {
        self.vm_atom_domain
    }

    #[inline(always)]
    fn local_node_str(&self) -> &str {
        self.local_node.unwrap_or("nonode@nohost")
    }

    #[inline(always)]
    fn local_creation(&self) -> u32 {
        self.local_creation
    }

    #[inline(always)]
    fn node_table(&self) -> &NodeIdentityTable {
        self.nodes.unwrap_or_else(|| fallback_node_table())
    }

    #[inline(always)]
    fn shared_cold_table(&self) -> Option<&SharedColdResourceTable> {
        match self.resources {
            ColdTableMut::Shared(table) => Some(table),
            ColdTableMut::Exclusive(_) | ColdTableMut::None => None,
        }
    }

    #[inline]
    fn write_boxed_words(&mut self, words: &[RawWord]) -> Result<RawWord, CoreEncodeError> {
        Ok(alloc_boxed_words_in_heap(&mut self.ctx.heap, words))
    }

    #[inline]
    fn write_detached_slab(&mut self, slab: &DetachedTermSlab) -> Result<RawWord, CoreEncodeError> {
        copy_detached_slab_into_heap(slab, &mut self.ctx.heap)
    }

    #[inline(always)]
    fn write_i64(&mut self, val: i64) -> Result<RawWord, CoreEncodeError> {
        if (SMALL_MIN..=SMALL_MAX).contains(&val) {
            Ok(RawWord::small(val))
        } else {
            Ok(from_i64(&mut self.ctx.heap, val))
        }
    }

    #[inline(always)]
    fn write_u64(&mut self, val: u64) -> Result<RawWord, CoreEncodeError> {
        if val <= SMALL_MAX as u64 {
            Ok(RawWord::small(val as i64))
        } else {
            Ok(from_u64(&mut self.ctx.heap, val))
        }
    }

    #[inline]
    fn write_i128(&mut self, val: i128) -> Result<RawWord, CoreEncodeError> {
        Ok(from_i128(&mut self.ctx.heap, val))
    }

    #[inline]
    fn write_u128(&mut self, val: u128) -> Result<RawWord, CoreEncodeError> {
        Ok(from_u128(&mut self.ctx.heap, val))
    }

    #[inline]
    fn write_bigint(&mut self, val: &BigInt) -> Result<RawWord, CoreEncodeError> {
        Ok(write_bigint_in_heap(&mut self.ctx.heap, val))
    }

    #[inline]
    fn write_f64(&mut self, val: f64) -> Result<RawWord, CoreEncodeError> {
        if !val.is_finite() {
            return Err(CoreEncodeError::NonFiniteFloat);
        }
        Ok(self.ctx.heap.alloc_float(val))
    }

    #[inline]
    fn write_binary(&mut self, bytes: &[u8]) -> Result<RawWord, CoreEncodeError> {
        try_alloc_binary_raw(&mut self.ctx.heap, bytes).map_err(|_| CoreEncodeError::SystemLimit)
    }

    #[inline(always)]
    fn write_cons(&mut self, head: RawWord, tail: RawWord) -> Result<RawWord, CoreEncodeError> {
        Ok(self.ctx.heap.alloc_cons(head, tail))
    }

    #[inline]
    fn write_tuple(&mut self, elems: &[RawWord]) -> Result<RawWord, CoreEncodeError> {
        if elems.is_empty() {
            return Ok(RawWord::EMPTY_TUPLE);
        }
        Ok(self.ctx.heap.alloc_tuple(elems))
    }

    #[inline]
    fn write_map_pairs(
        &mut self,
        pairs: &[(RawWord, RawWord)],
    ) -> Result<RawWord, CoreEncodeError> {
        write_map_pairs_in_heap(&mut self.ctx.heap, self.atoms, pairs)
    }

    fn write_cold_resource(
        &mut self,
        alloc_excl: impl FnOnce(&mut ColdResourceTable) -> ColdHandleId,
        alloc_shared: impl FnOnce(&SharedColdResourceTable) -> ColdRef,
    ) -> Result<RawWord, CoreEncodeError> {
        match &mut self.resources {
            ColdTableMut::Exclusive(tbl) => {
                let id = alloc_excl(tbl);
                Ok(alloc_untracked_cold_handle_in_heap(&mut self.ctx.heap, id))
            }
            ColdTableMut::Shared(tbl) => Ok(alloc_cold_handle_in_heap(
                &mut self.ctx.heap,
                &alloc_shared(tbl),
            )),
            ColdTableMut::None => Err(CoreEncodeError::MissingResourceTable),
        }
    }

    #[inline]
    fn write_bitstring(
        &mut self,
        bytes: &[u8],
        bits_in_last_byte: u8,
    ) -> Result<RawWord, CoreEncodeError> {
        write_bitstring_in_heap(&mut self.ctx.heap, bytes, bits_in_last_byte)
    }

    #[inline]
    fn write_export_fun(
        &mut self,
        module: u32,
        function: u32,
        arity: u8,
    ) -> Result<RawWord, CoreEncodeError> {
        let packed = (u64::from(module) << 32) | u64::from(function);
        Ok(self.ctx.heap.alloc_closure(
            CLOSURE_FLAG_EXT_FUN,
            packed,
            &[RawWord::small(i64::from(arity))],
        ))
    }

    #[inline]
    fn write_wire_fun(
        &mut self,
        module: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: i32,
        uniq: &[u8; 16],
        creator_pid: RawWord,
        free_vars: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        Ok(write_wire_fun_in_heap(
            &mut self.ctx.heap,
            module,
            index,
            arity,
            old_index,
            old_uniq,
            uniq,
            creator_pid,
            free_vars,
        ))
    }

    #[inline]
    fn write_native_record(
        &mut self,
        module: u32,
        name: u32,
        is_exported: bool,
        field_atoms: &[u32],
        vals: &[RawWord],
    ) -> Result<RawWord, CoreEncodeError> {
        write_native_record_in_heap(
            &mut self.ctx.heap,
            module,
            name,
            is_exported,
            field_atoms,
            vals,
        )
    }
}

/// Encode `value` directly into a live [`BifCtx<'call>`] young heap.
///
/// The sink carries no cold resource table and no node identity. Without
/// [`BifCtxSink::with_local_node`], local identities encode against
/// `"nonode@nohost"`; without [`BifCtxSink::with_node_table`], remote
/// identities intern their own node and creation in a process-wide fallback
/// node table. When the caller needs the VM's tables, attach them through
/// [`BifCtxSink::with_shared_cold_table`], [`BifCtxSink::with_node_table`],
/// and [`BifCtxSink::with_local_node`], or use the environment-aware
/// [`crate::BifEnv::encode`], which attaches them from the caller.
///
/// # Errors
///
/// Returns [`CoreEncodeError`] if encoding `value` fails.
#[inline]
pub fn encode_to_bif_ctx<'call, T: BeamEncode>(
    value: &T,
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
) -> Result<BifVal<'call>, CoreEncodeError> {
    let mut sink = BifCtxSink::new(ctx, atoms);
    sink.encode_val(value)
}

/// Relocate a fresh single-space `RegionOwner` (`SPACE_YOUNG`) in place into a
/// self-contained `SPACE_DETACHED` [`DetachedTermSlab`]. The young words move
/// into the slab unchanged, and one linear pass over the initialized prefix
/// rewrites each internal `SPACE_YOUNG` pointer in place; no per-term graph
/// walk from the root and no word copying happen. An immediate root is stored
/// as-is.
///
/// # Errors
///
/// Returns [`CoreEncodeError::SystemLimit`] if a heap object header is malformed.
pub fn owner_into_detached_slab(
    mut owner: RegionOwner,
    root: RawWord,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    let mut slab = owner
        .with_heap_mut(|h| DetachedTermSlab::from_heap(h, RawWord::nil()))
        .and_then(|(res, _)| res.ok())
        .ok_or(CoreEncodeError::SystemLimit)?;
    let swizzle = |w: RawWord| -> RawWord {
        if w.is_direct_ptr() && w.ptr_space() == SPACE_YOUNG {
            RawWord::direct(w.tag(), SPACE_DETACHED, w.ptr_index())
        } else {
            w
        }
    };
    if !root.is_direct_ptr() {
        slab.root = root;
        return Ok(slab);
    }
    let used = owner.young_top;
    owner.young.truncate(used);
    owner.young_top = 0;
    relocate_slab_slice(&mut owner.young, swizzle)?;
    slab.cold_refs = owner.cold.iter_carriers().cloned().collect();
    slab.bins = std::mem::replace(&mut owner.bins, OffHeapBinTable::new());
    slab.words = std::mem::replace(&mut owner.young, ProcWordVec::new_in(OriginAlloc::new()));
    slab.root = swizzle(root);
    Ok(slab)
}

/// Copy a `SPACE_DETACHED` [`DetachedTermSlab`] into a target [`HeapMut`] (`SPACE_YOUNG`
/// or `OverflowScratch`), supporting all OTP 29 boxed layouts.
///
/// The slab words are bulk-copied, one object walk relocates every internal
/// pointer, and the collected refc-binary headers are then resolved and
/// patched. Every word is placed and checked before anything is published, so
/// an error leaves `dst`'s allocation top, overflow, binaries, byte accounting
/// and cold custody unchanged.
///
/// # Errors
///
/// Returns [`CoreEncodeError::SystemLimit`] if a slab object header, extent or binary slot is
/// invalid.
pub fn copy_detached_slab_into_heap(
    slab: &DetachedTermSlab,
    dst: &mut HeapMut<'_>,
) -> Result<RawWord, CoreEncodeError> {
    if !slab.root.is_direct_ptr() || slab.words.is_empty() {
        return Ok(slab.root);
    }
    let len = slab.words.len();
    let top = dst.young_top;
    let young_end = top.checked_add(len).filter(|&end| end <= dst.young.len());

    // Place into young free space (above `young_top`, so still unpublished) or
    // into a local buffer bound for the overflow scratch.
    let mut overflow_words = Vec::new();
    let overflow_base = dst.overflow.as_ref().map_or(0, |ov| ov.words.len());
    let (root, refc_headers) = if let Some(end) = young_end {
        let target = &mut dst.young[top..end];
        target.copy_from_slice(&slab.words);
        let relocate = |w: RawWord| -> RawWord {
            if w.is_direct_ptr() && w.ptr_space() == SPACE_DETACHED {
                RawWord::direct(w.tag(), SPACE_YOUNG, top + w.ptr_index())
            } else {
                w
            }
        };
        let refc_headers = relocate_slab_slice(target, relocate)?;
        (relocate(slab.root), refc_headers)
    } else {
        overflow_words.extend_from_slice(&slab.words);
        let relocate = |w: RawWord| -> RawWord {
            if w.is_direct_ptr() && w.ptr_space() == SPACE_DETACHED {
                RawWord::overflow_ref(w.tag(), overflow_base + w.ptr_index())
            } else {
                w
            }
        };
        let refc_headers = relocate_slab_slice(&mut overflow_words, relocate)?;
        (relocate(slab.root), refc_headers)
    };
    let backings = refc_headers
        .iter()
        .map(|&at| slab_refc_backing(slab, at))
        .collect::<Result<Vec<_>, _>>()?;

    // Publish.
    for cold in &slab.cold_refs {
        dst.cold.insert_clone(cold);
    }
    for (&at, (shared, byte_len)) in refc_headers.iter().zip(backings) {
        let id = RawWord(u64::from(dst.bins.alloc_shared_arc(shared)));
        dst.note_refc_bin_young(byte_len);
        match young_end {
            Some(_) => dst.young[top + at + 1] = id,
            None => overflow_words[at + 1] = id,
        }
    }
    match young_end {
        Some(end) => dst.young_top = end,
        None => dst.overflow_mut().words.extend_from_slice(&overflow_words),
    }
    Ok(root)
}

/// The shared backing and byte length of the refc binary whose header is
/// `slab.words[at]`.
fn slab_refc_backing(
    slab: &DetachedTermSlab,
    at: usize,
) -> Result<(Arc<TrackedBinBox>, usize), CoreEncodeError> {
    let byte_len = RawWord::header_payload(slab.words[at].0);
    let src_id = slab
        .words
        .get(at + 1)
        .ok_or(CoreEncodeError::SystemLimit)?
        .0 as usize;
    let backing = slab
        .bins
        .slots
        .get(src_id)
        .and_then(|s| s.backing.as_ref())
        .ok_or(CoreEncodeError::SystemLimit)?;
    let shared = match backing {
        BinBacking::Shared(arc) if byte_len == arc.len() => Arc::clone(arc),
        BinBacking::Shared(arc) => {
            Arc::new(arc.prefix(byte_len).ok_or(CoreEncodeError::SystemLimit)?)
        }
        BinBacking::Writable(vec) => Arc::new(alloc_tracked_bin_box(
            vec.get(..byte_len).ok_or(CoreEncodeError::SystemLimit)?,
        )),
    };
    Ok((shared, byte_len))
}

/// Relocate every traced slot of the heap objects laid out in `words`, checking
/// that each object lies wholly inside `words`, and return the offsets of the
/// refc-binary headers.
fn relocate_slab_slice(
    words: &mut [RawWord],
    relocate: impl Fn(RawWord) -> RawWord,
) -> Result<Vec<usize>, CoreEncodeError> {
    let mut refc_headers = Vec::new();
    let mut at = 0;
    while at < words.len() {
        let first = words[at];
        if (first.0 & TAG_MASK) != TAG_HEADER {
            let pair = words
                .get_mut(at..at + 2)
                .ok_or(CoreEncodeError::SystemLimit)?;
            pair[0] = relocate(pair[0]);
            pair[1] = relocate(pair[1]);
            at += 2;
        } else {
            let layout = decode_header_layout(first.0).ok_or(CoreEncodeError::SystemLimit)?;
            let object = at
                .checked_add(layout.total_words)
                .and_then(|end| words.get_mut(at..end))
                .ok_or(CoreEncodeError::SystemLimit)?;
            let traced = object
                .get_mut(layout.traced_start..layout.traced_end)
                .ok_or(CoreEncodeError::SystemLimit)?;
            for slot in traced {
                *slot = relocate(*slot);
            }
            if (first.0 & HDR_SUBTAG_MASK) == HDR_REFC_BIN {
                refc_headers.push(at);
            }
            at += layout.total_words;
        }
    }
    Ok(refc_headers)
}

/// Encode `value` directly into a self-contained `SPACE_DETACHED` [`DetachedTermSlab`]
/// with explicit node identity context.
///
/// # Errors
///
/// Returns [`CoreEncodeError`] if encoding or detached extraction fails.
pub fn encode_to_detached_slab_with_node<T: BeamEncode>(
    value: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
    nodes: Option<&NodeIdentityTable>,
    local_node: &Atom,
    creation: u32,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    encode_detached(value, atoms, resources, nodes, local_node, creation, false)
}

fn encode_detached<T: BeamEncode>(
    value: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
    nodes: Option<&NodeIdentityTable>,
    local_node: &Atom,
    creation: u32,
    reject_resources: bool,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    let mut owner = RegionOwner::with_capacity(128, 0);
    let mut err = None;
    let out = owner.with_heap_mut(|h| {
        let mut sink = HeapMutSink::new(h, &atoms).with_local_node(local_node.as_str(), creation);
        sink.reject_resources = reject_resources;
        if let Some(ref shared) = resources {
            sink = sink.with_shared_cold_table(shared.as_ref());
        }
        if let Some(n) = nodes {
            sink = sink.with_node_table(n);
        }
        match value.encode_beam(&mut sink) {
            Ok(w) => w,
            Err(e) => {
                err = Some(e);
                RawWord::nil()
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    let (mut root, ov) = out.ok_or(CoreEncodeError::SystemLimit)?;
    if let Some(overflow) = ov {
        owner.absorb_overflow(overflow, 0, core::slice::from_mut(&mut root));
    }
    owner_into_detached_slab(owner, root)
}

/// Encode `value` directly into a self-contained `SPACE_DETACHED` [`DetachedTermSlab`].
///
/// # Errors
///
/// Returns [`CoreEncodeError`] if encoding or detached extraction fails.
pub fn encode_to_detached_slab<T: BeamEncode>(
    value: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    let nodes = atoms.node_table();
    let local_info = nodes
        .and_then(NodeIdentityTable::local)
        .and_then(|(name, creation)| {
            Atom::from_utf8(name.as_bytes())
                .ok()
                .map(|atom| (atom, creation))
        });
    let (local_node, creation) = match local_info {
        Some((ref atom, creation)) => (atom, creation),
        None => (default_local_node_atom(), 0),
    };
    encode_to_detached_slab_with_node(
        value,
        Arc::clone(&atoms),
        resources,
        nodes,
        local_node,
        creation,
    )
}

// ---------------------------------------------------------------------------
// BeamEncode & BeamDecode<'turn> Traits + Standard Implementations
// ---------------------------------------------------------------------------

/// Direct zero-AST encoder writing a Rust value into any [`TermSink`].
///
/// Derive with `#[derive(Encode)]` from `dreamvm::codec` or `dreamvm-nif`.
/// Primitive types (`bool`, `i64`, `String`, `Bytes`, `Atom`, `Pid`, ...),
/// `Vec<T>`, `Option<T>`, tuples, and `Result<T, E>` already implement this.
/// `Vec<u8>` encodes as a BEAM list of bytes; use [`Bytes`] for a binary.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `BeamEncode` (DREAM term encoder)",
    label = "this type cannot be encoded as a BEAM term",
    note = "add `#[derive(Encode)]` to your type, or use a built-in encodable type",
    note = "`Vec<u8>` encodes as a BEAM list; use `dreamvm::codec::Bytes` for a binary"
)]
pub trait BeamEncode {
    /// Write `self` directly into `sink`, returning its root [`RawWord`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if encoding or sink allocation fails.
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError>;
}

/// Direct decoder reading a Rust value from a `'a`-borrowed, `'turn`-branded
/// [`TurnDecoder`]. Borrowed shapes (`&'a str`, `&'a [u8]`) are zero-copy when
/// the binary's backing is directly borrowable (an off-heap `RefcBin`);
/// inline and shifted binaries pin bytes into [`TurnByteScratch`], which
/// allocates pages on first use. Implementations whose Rust output owns
/// memory (`String`, `Vec<T>`, `BigInt`, `OwnedTerm`) allocate that output.
///
/// Derive with `#[derive(Decode)]` from `dreamvm::codec` or `dreamvm-nif`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `BeamDecode` (DREAM term decoder)",
    label = "this type cannot be decoded from a BEAM term",
    note = "add `#[derive(Decode)]` to your type, or use a built-in decodable type"
)]
pub trait BeamDecode<'a>: Sized {
    /// Decode `Self` from `word` inside `dec`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if `word` does not match `Self`.
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError>;
}

impl<T: BeamEncode + ?Sized> BeamEncode for &T {
    #[inline(always)]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (**self).encode_beam(sink)
    }
}

impl<T: BeamEncode> BeamEncode for Box<T> {
    #[inline(always)]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (**self).encode_beam(sink)
    }
}

impl<'a, T: BeamDecode<'a>> BeamDecode<'a> for Box<T> {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        T::decode_beam(dec, word).map(Box::new)
    }
}

impl BeamEncode for RawWord {
    #[inline(always)]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_immediate(*self)
    }
}

impl<'a> BeamDecode<'a> for RawWord {
    #[inline(always)]
    fn decode_beam<'turn>(
        _dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Ok(word.raw())
    }
}

impl BeamEncode for bool {
    #[inline(always)]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_immediate(RawWord::atom(if *self { ATOM_TRUE } else { ATOM_FALSE }))
    }
}

impl<'a> BeamDecode<'a> for bool {
    #[inline(always)]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        match word.as_atom() {
            Some(ATOM_TRUE) => Ok(true),
            Some(ATOM_FALSE) => Ok(false),
            _ => Err(CoreDecodeError::WrongType {
                expected: "boolean atom",
                actual: describe_word_kind(dec.read, word),
            }),
        }
    }
}

static ATOM_OK_CACHE: CachedAtomKey = CachedAtomKey::new("ok");
static ATOM_ERROR_CACHE: CachedAtomKey = CachedAtomKey::new("error");
static ATOM_NIL_CACHE: CachedAtomKey = CachedAtomKey::new("nil");

impl BeamEncode for () {
    #[inline(always)]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_immediate(RawWord::EMPTY_TUPLE)
    }
}

impl<'a> BeamDecode<'a> for () {
    #[inline(always)]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        if word.as_atom() == Some(ATOM_OK) || word.raw().0 == EMPTY_TUPLE_RAW {
            Ok(())
        } else {
            Err(CoreDecodeError::WrongType {
                expected: "ok or {}",
                actual: describe_word_kind(dec.read, word),
            })
        }
    }
}

fn decode_i128_any<'a, 'turn>(
    dec: &TurnDecoder<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Result<i128, CoreDecodeError> {
    if let Some(s) = word.as_small() {
        return Ok(i128::from(s));
    }
    let Some(view) = read_bigint_view(dec.read, word) else {
        return Err(CoreDecodeError::WrongType {
            expected: "i128",
            actual: describe_word_kind(dec.read, word),
        });
    };
    let n = view.limb_count();
    if n > 2 {
        return Err(CoreDecodeError::OutOfRange { target: "i128" });
    }
    let lo = u128::from(view.limb(0));
    let hi = if n == 2 { u128::from(view.limb(1)) } else { 0 };
    let mag = (hi << 64) | lo;
    if view.is_negative {
        let min_mag = 1_u128 << 127;
        if mag == min_mag {
            Ok(i128::MIN)
        } else if mag < min_mag {
            Ok(-(mag as i128))
        } else {
            Err(CoreDecodeError::OutOfRange { target: "i128" })
        }
    } else if mag <= i128::MAX as u128 {
        Ok(mag as i128)
    } else {
        Err(CoreDecodeError::OutOfRange { target: "i128" })
    }
}

fn decode_u128_any<'a, 'turn>(
    dec: &TurnDecoder<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Result<u128, CoreDecodeError> {
    if let Some(s) = word.as_small() {
        return u128::try_from(s).map_err(|_| CoreDecodeError::OutOfRange { target: "u128" });
    }
    let Some(view) = read_bigint_view(dec.read, word) else {
        return Err(CoreDecodeError::WrongType {
            expected: "u128",
            actual: describe_word_kind(dec.read, word),
        });
    };
    if view.is_negative || view.limb_count() > 2 {
        return Err(CoreDecodeError::OutOfRange { target: "u128" });
    }
    let lo = u128::from(view.limb(0));
    let hi = if view.limb_count() == 2 {
        u128::from(view.limb(1))
    } else {
        0
    };
    Ok((hi << 64) | lo)
}

macro_rules! impl_signed_ints {
    ($($ty:ty => $name:literal),* $(,)?) => {
        $(
            impl BeamEncode for $ty {
                #[inline(always)]
                fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                    sink.write_i64(*self as i64)
                }
            }

            impl<'a> BeamDecode<'a> for $ty {
                #[inline]
                fn decode_beam<'turn>(
                    dec: &TurnDecoder<'a, 'turn>,
                    word: BrandWord<'turn>,
                ) -> Result<Self, CoreDecodeError> {
                    if let Some(s) = word.as_small() {
                        return <$ty>::try_from(s)
                            .map_err(|_| CoreDecodeError::OutOfRange { target: $name });
                    }
                    let full = decode_i128_any(dec, word)
                        .map_err(|e| match e {
                            CoreDecodeError::OutOfRange { .. } => {
                                CoreDecodeError::OutOfRange { target: $name }
                            }
                            CoreDecodeError::WrongType { actual, .. } => {
                                CoreDecodeError::WrongType {
                                    expected: $name,
                                    actual,
                                }
                            }
                            other => other,
                        })?;
                    <$ty>::try_from(full).map_err(|_| CoreDecodeError::OutOfRange { target: $name })
                }
            }
        )*
    };
}

impl_signed_ints!(
    i8 => "i8",
    i16 => "i16",
    i32 => "i32",
    i64 => "i64",
    isize => "isize",
);

macro_rules! impl_unsigned_ints {
    ($($ty:ty => $name:literal),* $(,)?) => {
        $(
            impl BeamEncode for $ty {
                #[inline(always)]
                fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                    sink.write_u64(*self as u64)
                }
            }

            impl<'a> BeamDecode<'a> for $ty {
                #[inline]
                fn decode_beam<'turn>(
                    dec: &TurnDecoder<'a, 'turn>,
                    word: BrandWord<'turn>,
                ) -> Result<Self, CoreDecodeError> {
                    if let Some(s) = word.as_small() {
                        return <$ty>::try_from(s)
                            .map_err(|_| CoreDecodeError::OutOfRange { target: $name });
                    }
                    let full = decode_u128_any(dec, word)
                        .map_err(|e| match e {
                            CoreDecodeError::OutOfRange { .. } => {
                                CoreDecodeError::OutOfRange { target: $name }
                            }
                            CoreDecodeError::WrongType { actual, .. } => {
                                CoreDecodeError::WrongType {
                                    expected: $name,
                                    actual,
                                }
                            }
                            other => other,
                        })?;
                    <$ty>::try_from(full).map_err(|_| CoreDecodeError::OutOfRange { target: $name })
                }
            }
        )*
    };
}

impl_unsigned_ints!(
    u8 => "u8",
    u16 => "u16",
    u32 => "u32",
    u64 => "u64",
    usize => "usize",
);

impl BeamEncode for i128 {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_i128(*self)
    }
}

impl<'a> BeamDecode<'a> for i128 {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        decode_i128_any(dec, word)
    }
}

impl BeamEncode for u128 {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_u128(*self)
    }
}

impl<'a> BeamDecode<'a> for u128 {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        decode_u128_any(dec, word)
    }
}

impl BeamEncode for BigInt {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_bigint(self)
    }
}

impl<'a> BeamDecode<'a> for BigInt {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        if let Some(s) = word.as_small() {
            return Ok(BigInt::from(s));
        }
        let Some(view) = read_bigint_view(dec.read, word) else {
            return Err(CoreDecodeError::WrongType {
                expected: "integer",
                actual: describe_word_kind(dec.read, word),
            });
        };
        let mut bytes_le = Vec::with_capacity(view.limb_count() * 8);
        for limb in view.limbs() {
            bytes_le.extend_from_slice(&limb.to_le_bytes());
        }
        let sign = if view.is_negative {
            Sign::Minus
        } else {
            Sign::Plus
        };
        Ok(BigInt::from_bytes_le(sign, &bytes_le))
    }
}

impl BeamEncode for f64 {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_f64(*self)
    }
}

impl<'a> BeamDecode<'a> for f64 {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        dec.read
            .as_float(word)
            .ok_or_else(|| CoreDecodeError::WrongType {
                expected: "float",
                actual: describe_word_kind(dec.read, word),
            })
    }
}

impl BeamEncode for f32 {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_f64(f64::from(*self))
    }
}

impl<'a> BeamDecode<'a> for f32 {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let f = f64::decode_beam(dec, word)?;
        let out = f as f32;
        if !out.is_finite() {
            return Err(CoreDecodeError::OutOfRange { target: "f32" });
        }
        Ok(out)
    }
}

impl BeamEncode for str {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_binary(self.as_bytes())
    }
}

impl<'a> BeamDecode<'a> for &'a str {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let bytes = dec.decode_bytes(word)?;
        core::str::from_utf8(bytes).map_err(|_| CoreDecodeError::InvalidUtf8)
    }
}

impl BeamEncode for String {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        self.as_str().encode_beam(sink)
    }
}

impl<'a> BeamDecode<'a> for String {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let bytes = read_binary_bytes_any_offset(dec.read, word).ok_or_else(|| {
            CoreDecodeError::WrongType {
                expected: "UTF-8 binary",
                actual: describe_word_kind(dec.read, word),
            }
        })?;
        String::from_utf8(bytes).map_err(|_| CoreDecodeError::InvalidUtf8)
    }
}

impl BeamEncode for [u8] {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_binary(self)
    }
}

impl<'a> BeamDecode<'a> for &'a [u8] {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        dec.decode_bytes(word)
    }
}

impl BeamEncode for Bytes {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_binary(self.as_slice())
    }
}

impl<'a> BeamDecode<'a> for Bytes {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let bytes = read_binary_bytes_any_offset(dec.read, word).ok_or_else(|| {
            CoreDecodeError::WrongType {
                expected: "binary",
                actual: describe_word_kind(dec.read, word),
            }
        })?;
        Ok(Bytes::from(bytes))
    }
}

#[cfg(feature = "serde")]
impl<T: serde::Serialize> BeamEncode for crate::types::Json<T> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let text = serde_json::to_vec(&self.0).map_err(|_| CoreEncodeError::JsonEncode)?;
        sink.write_binary(&text)
    }
}

#[cfg(feature = "serde")]
impl<'a, T: serde::de::DeserializeOwned> BeamDecode<'a> for crate::types::Json<T> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        serde_json::from_slice(dec.decode_bytes(word)?)
            .map(Self)
            .map_err(|_| CoreDecodeError::InvalidJson)
    }
}

impl BeamEncode for Atom {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.intern_atom_str(self.as_str())
    }
}

impl<'a> BeamDecode<'a> for Atom {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        resolve_erly_atom(dec.atoms, word.raw()).map_err(|_| CoreDecodeError::WrongType {
            expected: "atom",
            actual: describe_word_kind(dec.read, word),
        })
    }
}

impl BeamEncode for CorePid {
    #[inline(always)]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_immediate(self.raw())
    }
}

impl<'a> BeamDecode<'a> for CorePid {
    #[inline(always)]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        CorePid::from_raw(word.raw()).ok_or_else(|| CoreDecodeError::WrongType {
            expected: "local pid",
            actual: describe_word_kind(dec.read, word),
        })
    }
}

impl BeamEncode for ByteList {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut acc = RawWord::nil();
        for &byte in self.0.iter().rev() {
            acc = sink.write_cons(RawWord::small(i64::from(byte)), acc)?;
        }
        Ok(acc)
    }
}

impl<'a> BeamDecode<'a> for ByteList {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        Vec::<u8>::decode_beam(dec, word).map(ByteList)
    }
}

impl BeamEncode for ErlyPid {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let encoded = erly_pid_to_identity(
            sink.node_table(),
            sink.local_node_str(),
            sink.local_creation(),
            self,
        );
        if let Some(imm) = encoded.as_immediate() {
            sink.write_immediate(imm)
        } else {
            sink.write_boxed_words(encoded.as_words())
        }
    }
}

impl<'a> BeamDecode<'a> for ErlyPid {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let (local_node, creation) = dec.effective_local_node();
        let raw = word.raw();
        if raw.as_pid().is_some() {
            return identity_to_erly_pid(dec.effective_nodes(), local_node, creation, &[raw])
                .map_err(|_| CoreDecodeError::WrongType {
                    expected: "pid",
                    actual: describe_word_kind(dec.read, word),
                });
        }
        if let Some(words) = dec.read.object_slice(raw, TAG_BOXED)
            && let Ok(pid) =
                identity_to_erly_pid(dec.effective_nodes(), local_node, creation, words)
        {
            return Ok(pid);
        }
        Err(CoreDecodeError::WrongType {
            expected: "pid",
            actual: describe_word_kind(dec.read, word),
        })
    }
}

impl BeamEncode for ErlyPort {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let encoded = erly_port_to_identity(
            sink.node_table(),
            sink.local_node_str(),
            sink.local_creation(),
            self,
        );
        if let Some(imm) = encoded.as_immediate() {
            sink.write_immediate(imm)
        } else {
            sink.write_boxed_words(encoded.as_words())
        }
    }
}

impl<'a> BeamDecode<'a> for ErlyPort {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let (local_node, creation) = dec.effective_local_node();
        let raw = word.raw();
        if raw.as_port().is_some() {
            return identity_to_erly_port(dec.effective_nodes(), local_node, creation, &[raw])
                .map_err(|_| CoreDecodeError::WrongType {
                    expected: "port",
                    actual: describe_word_kind(dec.read, word),
                });
        }
        if let Some(words) = dec.read.object_slice(raw, TAG_BOXED)
            && let Ok(port) =
                identity_to_erly_port(dec.effective_nodes(), local_node, creation, words)
        {
            return Ok(port);
        }
        Err(CoreDecodeError::WrongType {
            expected: "port",
            actual: describe_word_kind(dec.read, word),
        })
    }
}

impl BeamEncode for ErlyRef {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let encoded = erly_ref_to_identity(
            sink.node_table(),
            sink.local_node_str(),
            sink.local_creation(),
            self,
        )
        .map_err(|_| CoreEncodeError::SystemLimit)?;
        sink.write_boxed_words(encoded.as_words())
    }
}

impl<'a> BeamDecode<'a> for ErlyRef {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let (local_node, creation) = dec.effective_local_node();
        let raw = word.raw();
        if let Some(words) = dec.read.object_slice(raw, TAG_BOXED)
            && let Ok(r) = identity_to_erly_ref(dec.effective_nodes(), local_node, creation, words)
        {
            return Ok(r);
        }
        Err(CoreDecodeError::WrongType {
            expected: "reference",
            actual: describe_word_kind(dec.read, word),
        })
    }
}

impl BeamEncode for DetachedTermSlab {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_detached_slab(self)
    }
}

// ---------------------------------------------------------------------------
// Direct Zero-Wire `BeamEncode` / `BeamDecode` for `erly_etf::Term`
// ---------------------------------------------------------------------------

enum EtfTermEncodeFrame<'a> {
    Term(&'a erly_etf::Term),
    BuildTuple(usize),
    BuildList(usize),
    BuildMap(usize),
    BuildNativeRecord {
        module: u32,
        name: u32,
        is_exported: bool,
        field_atoms: Vec<u32>,
    },
    BuildNewFun {
        module: u32,
        index: u32,
        arity: u8,
        old_index: i32,
        old_uniq: i32,
        uniq: [u8; 16],
        creator_pid: RawWord,
        num_free: usize,
    },
}

impl BeamEncode for erly_etf::Term {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut work = vec![EtfTermEncodeFrame::Term(self)];
        let mut vals: Vec<RawWord> = Vec::new();

        while let Some(frame) = work.pop() {
            match frame {
                EtfTermEncodeFrame::Term(term) => match term {
                    erly_etf::Term::SmallInteger(v) => {
                        vals.push(sink.write_u64(u64::from(*v))?);
                    }
                    erly_etf::Term::Integer(v) => {
                        vals.push(sink.write_i64(i64::from(*v))?);
                    }
                    erly_etf::Term::BigInt(b) => {
                        if b.digits.iter().all(|&d| d == 0) {
                            vals.push(sink.write_i64(0)?);
                        } else {
                            let sign = match b.sign {
                                erly_etf::Sign::Positive => Sign::Plus,
                                erly_etf::Sign::Negative => Sign::Minus,
                            };
                            let bi = BigInt::from_bytes_le(sign, &b.digits);
                            vals.push(sink.write_bigint(&bi)?);
                        }
                    }
                    erly_etf::Term::Float(ef) => {
                        vals.push(sink.write_f64(ef.value())?);
                    }
                    erly_etf::Term::Atom(a) => {
                        vals.push(sink.intern_atom_str(a.as_str())?);
                    }
                    erly_etf::Term::Nil => {
                        vals.push(sink.write_immediate(RawWord::nil())?);
                    }
                    erly_etf::Term::Binary(bytes) => {
                        vals.push(sink.write_binary(bytes)?);
                    }
                    erly_etf::Term::BitBinary(bb) => {
                        vals.push(sink.write_bitstring(bb.bytes(), bb.bits_in_last_byte())?);
                    }
                    erly_etf::Term::Pid(pid) => {
                        vals.push(pid.encode_beam(sink)?);
                    }
                    erly_etf::Term::Port(port) => {
                        vals.push(port.encode_beam(sink)?);
                    }
                    erly_etf::Term::Reference(r) => {
                        vals.push(r.encode_beam(sink)?);
                    }
                    erly_etf::Term::Export(exp) => {
                        let m = sink
                            .intern_atom_str(exp.module.as_str())?
                            .as_atom()
                            .ok_or(CoreEncodeError::SystemLimit)?;
                        let f = sink
                            .intern_atom_str(exp.function.as_str())?
                            .as_atom()
                            .ok_or(CoreEncodeError::SystemLimit)?;
                        vals.push(sink.write_export_fun(m, f, exp.arity)?);
                    }
                    erly_etf::Term::Tuple(elems) => {
                        if elems.is_empty() {
                            vals.push(sink.write_tuple(&[])?);
                        } else {
                            work.push(EtfTermEncodeFrame::BuildTuple(elems.len()));
                            for el in elems.iter().rev() {
                                work.push(EtfTermEncodeFrame::Term(el));
                            }
                        }
                    }
                    erly_etf::Term::List { elements, tail } => {
                        work.push(EtfTermEncodeFrame::BuildList(elements.len()));
                        work.push(EtfTermEncodeFrame::Term(tail));
                        for el in elements.iter().rev() {
                            work.push(EtfTermEncodeFrame::Term(el));
                        }
                    }
                    erly_etf::Term::Map(pairs) => {
                        if pairs.is_empty() {
                            vals.push(sink.write_map_pairs(&[])?);
                        } else {
                            work.push(EtfTermEncodeFrame::BuildMap(pairs.len()));
                            for (k, v) in pairs.iter().rev() {
                                work.push(EtfTermEncodeFrame::Term(v));
                                work.push(EtfTermEncodeFrame::Term(k));
                            }
                        }
                    }
                    erly_etf::Term::NativeRecord(rec) => {
                        let m = sink
                            .intern_atom_str(rec.module.as_str())?
                            .as_atom()
                            .ok_or(CoreEncodeError::SystemLimit)?;
                        let n = sink
                            .intern_atom_str(rec.name.as_str())?
                            .as_atom()
                            .ok_or(CoreEncodeError::SystemLimit)?;
                        let mut field_atoms = Vec::with_capacity(rec.fields.len());
                        for (fname, _) in &rec.fields {
                            let fa = sink
                                .intern_atom_str(fname.as_str())?
                                .as_atom()
                                .ok_or(CoreEncodeError::SystemLimit)?;
                            field_atoms.push(fa);
                        }
                        work.push(EtfTermEncodeFrame::BuildNativeRecord {
                            module: m,
                            name: n,
                            is_exported: rec.is_exported,
                            field_atoms,
                        });
                        for (_, v) in rec.fields.iter().rev() {
                            work.push(EtfTermEncodeFrame::Term(v));
                        }
                    }
                    erly_etf::Term::NewFun(fun) => {
                        let m = sink
                            .intern_atom_str(fun.module.as_str())?
                            .as_atom()
                            .ok_or(CoreEncodeError::SystemLimit)?;
                        let creator_pid = fun.pid.encode_beam(sink)?;
                        work.push(EtfTermEncodeFrame::BuildNewFun {
                            module: m,
                            index: fun.index,
                            arity: fun.arity,
                            old_index: fun.old_index,
                            old_uniq: fun.old_uniq,
                            uniq: fun.uniq,
                            creator_pid,
                            num_free: fun.free_vars.len(),
                        });
                        for fv in fun.free_vars.iter().rev() {
                            work.push(EtfTermEncodeFrame::Term(fv));
                        }
                    }
                },
                EtfTermEncodeFrame::BuildTuple(arity) => {
                    let start = vals
                        .len()
                        .checked_sub(arity)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    let tup = sink.write_tuple(&vals[start..])?;
                    vals.truncate(start);
                    vals.push(tup);
                }
                EtfTermEncodeFrame::BuildList(len) => {
                    let mut acc = vals.pop().ok_or(CoreEncodeError::SystemLimit)?;
                    for _ in 0..len {
                        let head = vals.pop().ok_or(CoreEncodeError::SystemLimit)?;
                        acc = sink.write_cons(head, acc)?;
                    }
                    vals.push(acc);
                }
                EtfTermEncodeFrame::BuildMap(pair_count) => {
                    let word_count = pair_count
                        .checked_mul(2)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    let start = vals
                        .len()
                        .checked_sub(word_count)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    let map_w = if pair_count <= 32 {
                        let mut stack_pairs = [(RawWord::NIL, RawWord::NIL); 32];
                        for (i, slot) in stack_pairs.iter_mut().take(pair_count).enumerate() {
                            *slot = (vals[start + i * 2], vals[start + i * 2 + 1]);
                        }
                        sink.write_map_pairs(&stack_pairs[..pair_count])?
                    } else {
                        let mut pairs = Vec::with_capacity(pair_count);
                        for i in 0..pair_count {
                            pairs.push((vals[start + i * 2], vals[start + i * 2 + 1]));
                        }
                        sink.write_map_pairs(&pairs)?
                    };
                    vals.truncate(start);
                    vals.push(map_w);
                }
                EtfTermEncodeFrame::BuildNativeRecord {
                    module,
                    name,
                    is_exported,
                    field_atoms,
                } => {
                    let start = vals
                        .len()
                        .checked_sub(field_atoms.len())
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    let rec_w = sink.write_native_record(
                        module,
                        name,
                        is_exported,
                        &field_atoms,
                        &vals[start..],
                    )?;
                    vals.truncate(start);
                    vals.push(rec_w);
                }
                EtfTermEncodeFrame::BuildNewFun {
                    module,
                    index,
                    arity,
                    old_index,
                    old_uniq,
                    uniq,
                    creator_pid,
                    num_free,
                } => {
                    let start = vals
                        .len()
                        .checked_sub(num_free)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    let fun_w = sink.write_wire_fun(
                        module,
                        index,
                        arity,
                        old_index,
                        old_uniq,
                        &uniq,
                        creator_pid,
                        &vals[start..],
                    )?;
                    vals.truncate(start);
                    vals.push(fun_w);
                }
            }
        }

        vals.pop().ok_or(CoreEncodeError::SystemLimit)
    }
}

enum EtfTermDecodeFrame<'turn> {
    Word(BrandWord<'turn>),
    BuildTuple(usize),
    BuildList(usize),
    BuildMap(usize),
    BuildNativeRecord {
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_names: Vec<Atom>,
    },
    BuildNewFun {
        arity: u8,
        uniq: [u8; 16],
        index: u32,
        module: Atom,
        old_index: i32,
        old_uniq: i32,
        pid: ErlyPid,
        num_free: usize,
    },
}

fn i64_to_etf_term(val: i64) -> erly_etf::Term {
    if let Ok(u) = u8::try_from(val) {
        erly_etf::Term::SmallInteger(u)
    } else if let Ok(i) = i32::try_from(val) {
        erly_etf::Term::Integer(i)
    } else {
        let sign = if val < 0 {
            erly_etf::Sign::Negative
        } else {
            erly_etf::Sign::Positive
        };
        let le = val.unsigned_abs().to_le_bytes();
        let used = le.iter().rposition(|&b| b != 0).map_or(1, |idx| idx + 1);
        erly_etf::Term::BigInt(erly_etf::BigInt {
            sign,
            digits: le[..used].to_vec(),
        })
    }
}

fn decode_sub_bin_bitstring<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    sub: &[RawWord],
) -> Option<erly_etf::Term> {
    let hdr = sub.first()?.0;
    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
    let orig_bin = BrandWord::from_raw_unchecked_brand(*sub.get(1)?);
    let byte_off = sub.get(2)?.0 as usize;
    let byte_len = sub.get(3)?.0 as usize;
    let orig_view = read_binary(read, orig_bin)?;
    let src = orig_view.as_slice();
    let total_bits = byte_len
        .checked_mul(8)?
        .checked_add(usize::from(bit_len_rem))?;
    if total_bits == 0 {
        return Some(erly_etf::Term::Binary(Vec::new()));
    }
    let start_bit = byte_off
        .checked_mul(8)?
        .checked_add(usize::from(bit_off_rem))?;
    let end_bit = start_bit.checked_add(total_bits)?;
    if end_bit > src.len().saturating_mul(8) {
        return None;
    }
    let out_bytes_len = total_bits.div_ceil(8);
    let mut out = vec![0u8; out_bytes_len];
    if bit_off_rem == 0 {
        if byte_len > 0 {
            out.get_mut(..byte_len)?
                .copy_from_slice(src.get(byte_off..byte_off + byte_len)?);
        }
        if bit_len_rem != 0 {
            let last = *src.get(byte_off + byte_len)?;
            *out.get_mut(byte_len)? = last & (0xFFu8 << (8 - bit_len_rem));
        }
    } else {
        for k in 0..total_bits {
            let sb = *src.get((start_bit + k) >> 3)?;
            let bit = (sb >> (7 - ((start_bit + k) & 7))) & 1;
            out[k >> 3] |= bit << (7 - (k & 7));
        }
    }
    if total_bits.is_multiple_of(8) {
        Some(erly_etf::Term::Binary(out))
    } else {
        let bb = erly_etf::BitBinary::new(out, (total_bits % 8) as u8).ok()?;
        Some(erly_etf::Term::BitBinary(bb))
    }
}

impl<'a> BeamDecode<'a> for erly_etf::Term {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let mut work = vec![EtfTermDecodeFrame::Word(word)];
        let mut vals: Vec<erly_etf::Term> = Vec::new();

        while let Some(frame) = work.pop() {
            match frame {
                EtfTermDecodeFrame::Word(bw) => {
                    let raw = bw.raw();
                    if let Some(s) = raw.as_small() {
                        vals.push(i64_to_etf_term(s));
                        continue;
                    }
                    if raw.is_nil() {
                        vals.push(erly_etf::Term::Nil);
                        continue;
                    }
                    if raw.0 == EMPTY_TUPLE_RAW {
                        vals.push(erly_etf::Term::Tuple(Vec::new()));
                        continue;
                    }
                    if raw.as_atom().is_some() {
                        vals.push(erly_etf::Term::Atom(Atom::decode_beam(dec, bw)?));
                        continue;
                    }
                    if raw.as_pid().is_some() {
                        vals.push(erly_etf::Term::Pid(ErlyPid::decode_beam(dec, bw)?));
                        continue;
                    }
                    if raw.as_port().is_some() {
                        vals.push(erly_etf::Term::Port(ErlyPort::decode_beam(dec, bw)?));
                        continue;
                    }
                    let tag = pointer_tag(raw);
                    if tag == Some(TAG_CONS) {
                        let mut spine = Vec::new();
                        let mut cur = bw;
                        while let Some((h, t)) = dec.read.as_cons(cur) {
                            spine.push(h);
                            cur = t;
                        }
                        work.push(EtfTermDecodeFrame::BuildList(spine.len()));
                        work.push(EtfTermDecodeFrame::Word(cur));
                        for el in spine.into_iter().rev() {
                            work.push(EtfTermDecodeFrame::Word(el));
                        }
                        continue;
                    }
                    if tag == Some(TAG_TUPLE) {
                        let arity = dec.read.tuple_arity(bw).ok_or(CoreDecodeError::WrongType {
                            expected: "tuple",
                            actual: "corrupt tuple header",
                        })?;
                        if arity == 0 {
                            vals.push(erly_etf::Term::Tuple(Vec::new()));
                        } else {
                            work.push(EtfTermDecodeFrame::BuildTuple(arity));
                            for idx1 in (1..=arity).rev() {
                                let el = dec.read.tuple_element_1based(bw, idx1).ok_or(
                                    CoreDecodeError::WrongType {
                                        expected: "tuple element",
                                        actual: "truncated tuple",
                                    },
                                )?;
                                work.push(EtfTermDecodeFrame::Word(el));
                            }
                        }
                        continue;
                    }
                    if let Some(f) = dec.read.as_float(bw) {
                        let ef = erly_etf::EtfFloat::try_from(f).map_err(|_| {
                            CoreDecodeError::WrongType {
                                expected: "finite float",
                                actual: "non-finite float",
                            }
                        })?;
                        vals.push(erly_etf::Term::Float(ef));
                        continue;
                    }
                    if let Some(view) = read_bigint_view(dec.read, bw) {
                        let mut le = Vec::with_capacity(view.limb_count() * 8);
                        for limb in view.limbs() {
                            le.extend_from_slice(&limb.to_le_bytes());
                        }
                        let used = le.iter().rposition(|&b| b != 0).map_or(1, |idx| idx + 1);
                        le.truncate(used);
                        let sign = if view.is_negative {
                            erly_etf::Sign::Negative
                        } else {
                            erly_etf::Sign::Positive
                        };
                        vals.push(erly_etf::Term::BigInt(erly_etf::BigInt {
                            sign,
                            digits: le,
                        }));
                        continue;
                    }
                    if let Some(bin_view) = read_binary(dec.read, bw) {
                        vals.push(erly_etf::Term::Binary(bin_view.as_slice().to_vec()));
                        continue;
                    }
                    if tag == Some(TAG_BOXED) {
                        let tail = dec.read.object_slice(raw, TAG_BOXED).ok_or(
                            CoreDecodeError::WrongType {
                                expected: "term",
                                actual: "out-of-bounds boxed pointer",
                            },
                        )?;
                        let hdr = tail
                            .first()
                            .ok_or(CoreDecodeError::WrongType {
                                expected: "term",
                                actual: "empty boxed pointer",
                            })?
                            .0;
                        match hdr & HDR_SUBTAG_MASK {
                            HDR_SUB_BIN => {
                                let bt = decode_sub_bin_bitstring(dec.read, tail).ok_or(
                                    CoreDecodeError::WrongType {
                                        expected: "bitstring",
                                        actual: "corrupt sub-binary",
                                    },
                                )?;
                                vals.push(bt);
                                continue;
                            }
                            HDR_FLATMAP | HDR_HAMT_NODE => {
                                let pairs = checked_map_pairs(dec.read, raw)?;
                                if pairs.is_empty() {
                                    vals.push(erly_etf::Term::Map(Vec::new()));
                                } else {
                                    work.push(EtfTermDecodeFrame::BuildMap(pairs.len()));
                                    for &(k, v) in pairs.iter().rev() {
                                        work.push(EtfTermDecodeFrame::Word(
                                            BrandWord::from_raw_unchecked_brand(v),
                                        ));
                                        work.push(EtfTermDecodeFrame::Word(
                                            BrandWord::from_raw_unchecked_brand(k),
                                        ));
                                    }
                                }
                                continue;
                            }
                            HDR_COLD_HANDLE => {
                                let word1 = tail
                                    .get(1)
                                    .ok_or(CoreDecodeError::WrongType {
                                        expected: "reference",
                                        actual: "truncated cold handle",
                                    })?
                                    .0;
                                let (local_node, creation) = dec.effective_local_node();
                                let numbers = local_ref_wire_numbers(hdr, word1);
                                let r = ErlyRef::new(local_node.clone(), creation, &numbers)
                                    .map_err(|_| CoreDecodeError::WrongType {
                                        expected: "reference",
                                        actual: "invalid cold handle ref",
                                    })?;
                                vals.push(erly_etf::Term::Reference(r));
                                continue;
                            }
                            HDR_EXTERNAL_ID => {
                                let kind = HeaderWord(hdr).flags() & 0b11;
                                match kind {
                                    0 => vals
                                        .push(erly_etf::Term::Pid(ErlyPid::decode_beam(dec, bw)?)),
                                    1 => vals.push(erly_etf::Term::Port(ErlyPort::decode_beam(
                                        dec, bw,
                                    )?)),
                                    2 => vals.push(erly_etf::Term::Reference(
                                        ErlyRef::decode_beam(dec, bw)?,
                                    )),
                                    _ => {
                                        return Err(CoreDecodeError::WrongType {
                                            expected: "external identity",
                                            actual: "unknown external identity subkind",
                                        });
                                    }
                                }
                                continue;
                            }
                            HDR_NATIVE_REC => {
                                let len = RawWord::header_payload(hdr);
                                let is_exported = RawWord::native_rec_is_exported(hdr);
                                let packed = tail
                                    .get(1)
                                    .ok_or(CoreDecodeError::WrongType {
                                        expected: "native record",
                                        actual: "truncated native record",
                                    })?
                                    .0;
                                let m_atom = resolve_erly_atom(
                                    dec.atoms,
                                    RawWord::atom((packed >> 32) as u32),
                                )
                                .map_err(|_| {
                                    CoreDecodeError::WrongType {
                                        expected: "record module atom",
                                        actual: "unknown atom",
                                    }
                                })?;
                                let n_atom =
                                    resolve_erly_atom(dec.atoms, RawWord::atom(packed as u32))
                                        .map_err(|_| CoreDecodeError::WrongType {
                                            expected: "record name atom",
                                            actual: "unknown atom",
                                        })?;
                                let kt_w = *tail.get(2).ok_or(CoreDecodeError::WrongType {
                                    expected: "record key tuple",
                                    actual: "truncated native record",
                                })?;
                                let rec_vals =
                                    tail.get(3..3 + len).ok_or(CoreDecodeError::WrongType {
                                        expected: "record fields",
                                        actual: "truncated native record",
                                    })?;
                                let mut field_names = Vec::with_capacity(len);
                                if len > 0 {
                                    let kt_bw = BrandWord::from_raw_unchecked_brand(kt_w);
                                    for idx1 in 1..=len {
                                        let kw = dec.read.tuple_element_1based(kt_bw, idx1).ok_or(
                                            CoreDecodeError::WrongType {
                                                expected: "record field atom",
                                                actual: "truncated key tuple",
                                            },
                                        )?;
                                        field_names.push(Atom::decode_beam(dec, kw)?);
                                    }
                                }
                                work.push(EtfTermDecodeFrame::BuildNativeRecord {
                                    module: m_atom,
                                    name: n_atom,
                                    is_exported,
                                    field_names,
                                });
                                for &rv in rec_vals.iter().rev() {
                                    work.push(EtfTermDecodeFrame::Word(
                                        BrandWord::from_raw_unchecked_brand(rv),
                                    ));
                                }
                                continue;
                            }
                            HDR_CLOSURE => {
                                let flags = ((hdr >> 7) & 0xFF) as u8;
                                let payload = RawWord::header_payload(hdr);
                                let packed = tail
                                    .get(1)
                                    .ok_or(CoreDecodeError::WrongType {
                                        expected: "fun",
                                        actual: "truncated closure",
                                    })?
                                    .0;
                                if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                                    let arity_w =
                                        tail.get(2).ok_or(CoreDecodeError::WrongType {
                                            expected: "export arity",
                                            actual: "truncated export closure",
                                        })?;
                                    let arity = arity_w
                                        .as_small()
                                        .and_then(|v| u8::try_from(v).ok())
                                        .ok_or(CoreDecodeError::WrongType {
                                            expected: "u8 export arity",
                                            actual: "out-of-range export arity",
                                        })?;
                                    let m_atom = resolve_erly_atom(
                                        dec.atoms,
                                        RawWord::atom((packed >> 32) as u32),
                                    )
                                    .map_err(|_| CoreDecodeError::WrongType {
                                        expected: "export module atom",
                                        actual: "unknown atom",
                                    })?;
                                    let f_atom =
                                        resolve_erly_atom(dec.atoms, RawWord::atom(packed as u32))
                                            .map_err(|_| CoreDecodeError::WrongType {
                                                expected: "export function atom",
                                                actual: "unknown atom",
                                            })?;
                                    vals.push(erly_etf::Term::Export(erly_etf::Export {
                                        module: m_atom,
                                        function: f_atom,
                                        arity,
                                    }));
                                    continue;
                                } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 && payload == 1 {
                                    let m_atom = resolve_erly_atom(
                                        dec.atoms,
                                        RawWord::atom((packed >> 32) as u32),
                                    )
                                    .map_err(|_| CoreDecodeError::WrongType {
                                        expected: "fun module atom",
                                        actual: "unknown atom",
                                    })?;
                                    let arity = (packed & 0xFF) as u8;
                                    let fv = *tail.get(2).ok_or(CoreDecodeError::WrongType {
                                        expected: "native fun handle",
                                        actual: "truncated native fun",
                                    })?;
                                    let (local_node, creation) = dec.effective_local_node();
                                    let pid = ErlyPid::new(local_node.clone(), 1, 0, creation);
                                    work.push(EtfTermDecodeFrame::BuildNewFun {
                                        arity,
                                        uniq: NATIVE_FUN_WIRE_MAGIC,
                                        index: 0,
                                        module: m_atom,
                                        old_index: i32::from(arity),
                                        old_uniq: 0,
                                        pid,
                                        num_free: 1,
                                    });
                                    work.push(EtfTermDecodeFrame::Word(
                                        BrandWord::from_raw_unchecked_brand(fv),
                                    ));
                                    continue;
                                } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 && payload >= 4 {
                                    let env_len = payload - 4;
                                    let index = (packed >> 32) as u32;
                                    let m_atom =
                                        resolve_erly_atom(dec.atoms, RawWord::atom(packed as u32))
                                            .map_err(|_| CoreDecodeError::WrongType {
                                                expected: "fun module atom",
                                                actual: "unknown atom",
                                            })?;
                                    let meta0 = tail.get(2).and_then(|w| w.as_small()).ok_or(
                                        CoreDecodeError::WrongType {
                                            expected: "wire fun metadata",
                                            actual: "corrupt wire fun",
                                        },
                                    )?;
                                    let arity = ((meta0 >> 32) & 0xFF) as u8;
                                    let old_index = (meta0 as u32) as i32;
                                    let old_uniq = tail.get(3).and_then(|w| w.as_small()).ok_or(
                                        CoreDecodeError::WrongType {
                                            expected: "wire fun old_uniq",
                                            actual: "corrupt wire fun",
                                        },
                                    )? as i32;
                                    let uniq_w = BrandWord::from_raw_unchecked_brand(
                                        *tail.get(4).ok_or(CoreDecodeError::WrongType {
                                            expected: "wire fun uniq",
                                            actual: "truncated wire fun",
                                        })?,
                                    );
                                    let uniq_view = read_binary(dec.read, uniq_w).ok_or(
                                        CoreDecodeError::WrongType {
                                            expected: "16-byte fun uniq",
                                            actual: "non-binary fun uniq",
                                        },
                                    )?;
                                    let uniq: [u8; 16] =
                                        uniq_view.as_slice().try_into().map_err(|_| {
                                            CoreDecodeError::WrongType {
                                                expected: "16-byte fun uniq",
                                                actual: "wrong uniq length",
                                            }
                                        })?;
                                    let creator_bw = BrandWord::from_raw_unchecked_brand(
                                        *tail.get(5).ok_or(CoreDecodeError::WrongType {
                                            expected: "fun creator pid",
                                            actual: "truncated wire fun",
                                        })?,
                                    );
                                    let pid = ErlyPid::decode_beam(dec, creator_bw)?;
                                    let fvs = tail.get(6..6 + env_len).ok_or(
                                        CoreDecodeError::WrongType {
                                            expected: "fun free_vars",
                                            actual: "truncated wire fun",
                                        },
                                    )?;
                                    work.push(EtfTermDecodeFrame::BuildNewFun {
                                        arity,
                                        uniq,
                                        index,
                                        module: m_atom,
                                        old_index,
                                        old_uniq,
                                        pid,
                                        num_free: env_len,
                                    });
                                    for &fv in fvs.iter().rev() {
                                        work.push(EtfTermDecodeFrame::Word(
                                            BrandWord::from_raw_unchecked_brand(fv),
                                        ));
                                    }
                                    continue;
                                } else {
                                    return Err(CoreDecodeError::WrongType {
                                        expected: "externalizable ETF term",
                                        actual: "local compiled fun",
                                    });
                                }
                            }
                            _ => {}
                        }
                        if let Ok(r) = ErlyRef::decode_beam(dec, bw) {
                            vals.push(erly_etf::Term::Reference(r));
                            continue;
                        }
                    }
                    return Err(CoreDecodeError::WrongType {
                        expected: "ETF term",
                        actual: describe_word_kind(dec.read, bw),
                    });
                }
                EtfTermDecodeFrame::BuildTuple(arity) => {
                    let start = vals.len() - arity;
                    let elems = vals.drain(start..).collect();
                    vals.push(erly_etf::Term::Tuple(elems));
                }
                EtfTermDecodeFrame::BuildList(len) => {
                    let tail = vals.pop().ok_or(CoreDecodeError::WrongType {
                        expected: "list tail",
                        actual: "empty decode stack",
                    })?;
                    let start = vals.len() - len;
                    let elements = vals.drain(start..).collect();
                    vals.push(erly_etf::Term::List {
                        elements,
                        tail: Box::new(tail),
                    });
                }
                EtfTermDecodeFrame::BuildMap(pair_count) => {
                    let start = vals.len() - pair_count * 2;
                    let mut iter = vals.drain(start..);
                    let mut pairs = Vec::with_capacity(pair_count);
                    while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                        pairs.push((k, v));
                    }
                    drop(iter);
                    vals.push(erly_etf::Term::Map(pairs));
                }
                EtfTermDecodeFrame::BuildNativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                } => {
                    let start = vals.len() - field_names.len();
                    let field_vals = vals.drain(start..);
                    let fields = field_names.into_iter().zip(field_vals).collect();
                    vals.push(erly_etf::Term::native_record(erly_etf::NativeRecord {
                        module,
                        name,
                        is_exported,
                        fields,
                    }));
                }
                EtfTermDecodeFrame::BuildNewFun {
                    arity,
                    uniq,
                    index,
                    module,
                    old_index,
                    old_uniq,
                    pid,
                    num_free,
                } => {
                    let start = vals.len() - num_free;
                    let free_vars = vals.drain(start..).collect();
                    vals.push(erly_etf::Term::new_fun(erly_etf::NewFun {
                        size: 0,
                        arity,
                        uniq,
                        index,
                        module,
                        old_index,
                        old_uniq,
                        pid,
                        free_vars,
                    }));
                }
            }
        }

        vals.pop().ok_or(CoreDecodeError::WrongType {
            expected: "ETF term",
            actual: "empty decode stack",
        })
    }
}

/// Process-independent detached BEAM term (`Send + Sync + Clone`), retaining any
/// off-heap binaries, resources, closures, and VM identity tables needed for
/// zero-AST re-injection or deferred typed decoding.
#[derive(Clone)]
pub struct OwnedTerm {
    inner: Arc<OwnedTermInner>,
}

struct OwnedTermInner {
    slab: DetachedTermSlab,
    atoms: Option<Arc<AtomTable>>,
    resources: Option<Arc<SharedColdResourceTable>>,
    nodes: Option<Arc<NodeIdentityTable>>,
    local_node: Atom,
    creation: u32,
    off_vm_atoms: bool,
    root_atom_cache: Option<Atom>,
}

/// Exact term equality, `=:=`: atoms compare by text, whichever atom table
/// holds them; `1 =/= 1.0`; `0.0 =/= -0.0` (OTP 27 and later); maps compare
/// by their key/value sets; pids, ports and references by node, creation and
/// identifiers. These are the rules of `eq()` in OTP's `erl_utils.h`.
///
/// The comparison uses each term's `term_to_binary(Term, [deterministic])`
/// encoding, which is equal exactly when the terms are `=:=`. A term that has
/// no external encoding here, such as a local fun, equals only itself.
impl PartialEq for OwnedTerm {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
            || matches!(
                (self.canonical_bytes(), other.canonical_bytes()),
                (Some(a), Some(b)) if a == b
            )
    }
}

impl Eq for OwnedTerm {}

/// Consistent with `=:=`: equal terms hash their equal canonical encodings.
impl std::hash::Hash for OwnedTerm {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.canonical_bytes().hash(state);
    }
}

impl fmt::Debug for OwnedTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OwnedTerm({})", self.display_limited(512))
    }
}

/// Erlang term syntax, as `erlang:display/1` prints the term: `{badmatch,3}`,
/// `[1,2]`, `'Quoted Atom'`, and a remote pid as `<Channel.Number.Serial>`.
///
/// The output has no length limit, and a term that shares subterms prints
/// each share in full, so a small term can print enormously. Use
/// [`OwnedTerm::display_limited`] for text from an untrusted source.
impl fmt::Display for OwnedTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.render(None) {
            Some(bytes) => f.write_str(&String::from_utf8_lossy(&bytes)),
            None => f.write_str(&self.fallback_display()),
        }
    }
}

/// What the term printer needs to spell a remote pid, port, or reference: the
/// node table the term was detached with.
struct NodeTablePrinter<'a> {
    nodes: &'a NodeIdentityTable,
    atoms: &'a AtomTable,
}

impl dreamvm_core_heap::term_printer::TermPrinterHost for NodeTablePrinter<'_> {
    fn external_identity(&self, words: &[RawWord]) -> Option<String> {
        dreamvm_core_heap::term_printer::external_identity_text(self.nodes, self.atoms, words)
    }

    fn local_fun(
        &self,
        _flags: u8,
        _packed: u64,
    ) -> Option<dreamvm_core_heap::term_printer::LocalFunIdentity> {
        None
    }

    /// Loaded code is out of reach here: a local fun prints as `#Fun<>`.
    fn knows_local_funs(&self) -> bool {
        false
    }
}

impl OwnedTerm {
    /// [`Display`](fmt::Display) text cut to at most `max_bytes` bytes of UTF-8
    /// (at a character boundary), then `...` when the term did not fit. The
    /// printer stops at the cap, so this is cheap however large the term would
    /// print.
    #[must_use]
    pub fn display_limited(&self, max_bytes: usize) -> String {
        let mut text = match self.render(Some(max_bytes.saturating_add(1))) {
            Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            None => self.fallback_display(),
        };
        if text.len() > max_bytes {
            let mut end = max_bytes;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("...");
        }
        text
    }

    /// Safe fallback text when an [`OwnedTerm`] has no atom table attached or cannot be rendered.
    fn fallback_display(&self) -> String {
        if let Some(atom) = self.as_atom() {
            atom.as_str().to_owned()
        } else if let Some(n) = self.as_i64() {
            n.to_string()
        } else {
            "<term>".to_owned()
        }
    }

    /// The `%T` bytes of this term, up to `max_bytes`. A remote identity is
    /// spelled through the node table the term was detached with; a local fun,
    /// whose entry only loaded code knows, prints as `#Fun<>`.
    fn render(&self, max_bytes: Option<usize>) -> Option<Vec<u8>> {
        let inner = &*self.inner;
        let atoms = inner.atoms.as_deref()?;
        let slab = &inner.slab;
        let host = inner
            .nodes
            .as_deref()
            .map(|nodes| NodeTablePrinter { nodes, atoms });
        let host = host
            .as_ref()
            .map(|host| host as &dyn dreamvm_core_heap::term_printer::TermPrinterHost);
        slab.with_turn_read(&[], |read, _| {
            dreamvm_core_heap::term_printer::render_term(
                read,
                atoms,
                host,
                slab.root,
                i64::MAX,
                max_bytes,
            )
            .ok()
        })
    }
}

fn off_vm_atom_table() -> Arc<AtomTable> {
    static SHARED_OFF_VM_ATOMS: OnceLock<std::sync::RwLock<Arc<AtomTable>>> = OnceLock::new();
    let cell = SHARED_OFF_VM_ATOMS
        .get_or_init(|| std::sync::RwLock::new(Arc::new(AtomTable::with_bootstrap())));
    {
        let guard = cell.read().unwrap_or_else(|e| e.into_inner());
        if guard.len() <= 32_768 {
            return Arc::clone(&guard);
        }
    }
    let mut guard = cell.write().unwrap_or_else(|e| e.into_inner());
    if guard.len() > 32_768 {
        *guard = Arc::new(AtomTable::with_bootstrap());
    }
    Arc::clone(&guard)
}

impl OwnedTerm {
    /// Construct an [`OwnedTerm`] from a VM-produced [`DetachedTermSlab`] and its owning VM tables.
    #[must_use]
    pub fn from_vm_slab(
        slab: DetachedTermSlab,
        atoms: Arc<AtomTable>,
        resources: Option<Arc<SharedColdResourceTable>>,
        nodes: Option<Arc<NodeIdentityTable>>,
        local_node: Atom,
        creation: u32,
    ) -> Self {
        let root_atom_cache = slab
            .root
            .as_atom()
            .and_then(|id| atoms.resolve(id))
            .and_then(|s| Atom::from_utf8(s.as_bytes()).ok());
        Self {
            inner: Arc::new(OwnedTermInner {
                slab,
                atoms: Some(atoms),
                resources,
                nodes,
                local_node,
                creation,
                off_vm_atoms: false,
                root_atom_cache,
            }),
        }
    }

    /// Encode any [`BeamEncode`] value into an off-VM [`OwnedTerm`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if `value` fails validation (such as a non-finite float).
    pub fn encode<T: BeamEncode>(value: &T) -> Result<Self, CoreEncodeError> {
        let atoms = off_vm_atom_table();
        let slab = encode_detached(
            value,
            Arc::clone(&atoms),
            None,
            None,
            default_local_node_atom(),
            0,
            true,
        )?;
        let root_atom_cache = slab
            .root
            .as_atom()
            .and_then(|id| atoms.resolve(id))
            .and_then(|s| Atom::from_utf8(s.as_bytes()).ok());
        Ok(Self {
            inner: Arc::new(OwnedTermInner {
                slab,
                atoms: Some(atoms),
                resources: None,
                nodes: None,
                local_node: default_local_node_atom().clone(),
                creation: 0,
                off_vm_atoms: true,
                root_atom_cache,
            }),
        })
    }

    /// Construct an [`OwnedTerm`] holding the empty list `[]`.
    #[allow(clippy::missing_panics_doc)]
    #[must_use]
    pub fn nil() -> Self {
        Self::encode(&Vec::<i64>::new()).expect("empty list encoding into OwnedTerm is infallible")
    }

    /// Construct an [`OwnedTerm`] holding a signed 64-bit integer.
    #[allow(clippy::missing_panics_doc)]
    #[must_use]
    pub fn from_i64(value: i64) -> Self {
        Self::encode(&value).expect("i64 encoding into OwnedTerm is infallible")
    }

    /// Construct an [`OwnedTerm`] holding a 60-bit immediate small integer if `value` fits.
    #[must_use]
    pub fn small(value: i64) -> Option<Self> {
        (dreamvm_core_word::SMALL_MIN..=dreamvm_core_word::SMALL_MAX)
            .contains(&value)
            .then(|| Self::from_i64(value))
    }

    /// Construct an [`OwnedTerm`] holding `atom`.
    #[allow(clippy::missing_panics_doc)]
    #[must_use]
    pub fn from_atom(atom: Atom) -> Self {
        Self::encode(&atom).expect("Atom is already validated <= 255 characters")
    }

    /// Construct a portable [`OwnedTerm`] holding `atom`.
    #[inline]
    #[must_use]
    pub fn portable_atom(atom: Atom) -> Self {
        Self::from_atom(atom)
    }

    /// Construct a portable [`OwnedTerm`] holding a small integer when `value` fits in 60 bits.
    #[inline]
    #[must_use]
    pub fn portable_small(value: i64) -> Option<Self> {
        Self::small(value)
    }

    /// Borrow the underlying [`DetachedTermSlab`].
    #[inline]
    #[must_use]
    pub fn slab(&self) -> &DetachedTermSlab {
        &self.inner.slab
    }

    /// Consume this [`OwnedTerm`] and return its underlying [`DetachedTermSlab`] without
    /// re-encoding when uniquely owned.
    #[inline]
    #[must_use]
    pub fn into_slab(self) -> Option<DetachedTermSlab> {
        Arc::try_unwrap(self.inner).ok().map(|inner| inner.slab)
    }

    /// Borrow the cached root [`Atom`] when this [`OwnedTerm`] holds an atom.
    #[inline]
    #[must_use]
    pub fn as_portable_atom(&self) -> Option<&Atom> {
        self.inner.root_atom_cache.as_ref()
    }

    /// Inspect as a small `i64` when the root term is an immediate small integer.
    #[inline]
    #[must_use]
    pub fn as_portable_small(&self) -> Option<i64> {
        self.inner.slab.root.as_small()
    }

    /// Inspect as an [`Atom`] when the root term is an atom.
    #[must_use]
    pub fn as_atom(&self) -> Option<Atom> {
        if let Some(ref cached) = self.inner.root_atom_cache {
            return Some(cached.clone());
        }
        resolve_erly_atom(self.atoms(), self.inner.slab.root).ok()
    }

    /// Inspect as an `i64` when the root term is an integer within `i64` range.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        if let Some(small) = self.inner.slab.root.as_small() {
            return Some(small);
        }
        self.decode::<i64>().ok()
    }

    fn atoms(&self) -> &Arc<AtomTable> {
        static BOOTSTRAP: OnceLock<Arc<AtomTable>> = OnceLock::new();
        self.inner
            .atoms
            .as_ref()
            .unwrap_or_else(|| BOOTSTRAP.get_or_init(|| Arc::new(AtomTable::with_bootstrap())))
    }

    /// Inspect the detached term in place. Child words and views are scoped
    /// to this callback.
    ///
    /// ```compile_fail
    /// use dreamvm_nif::OwnedTerm;
    /// let term = OwnedTerm::from(42);
    /// let escaped = term.with_view(|cursor| cursor.root());
    /// ```
    pub fn with_view<R>(
        &self,
        inspect: impl for<'a, 'call> FnOnce(crate::TermCursor<'a, 'call>) -> R,
    ) -> R {
        self.with_decoder(|decoder, root| inspect(crate::TermCursor::new(decoder, root)))
    }

    fn with_decoder<R>(
        &self,
        inspect: impl for<'a, 'call> FnOnce(&TurnDecoder<'a, 'call>, BrandWord<'call>) -> R,
    ) -> R {
        let scratch = TurnByteScratch::new();
        self.inner.slab.with_turn_read(&[], |read, root| {
            let atoms = self.atoms();
            let nodes = self.inner.nodes.as_ref();
            let resources = self.inner.resources.as_ref();
            let mut decoder = TurnDecoder::new(read, atoms, &scratch)
                .with_local_node(&self.inner.local_node, self.inner.creation);
            if !self.inner.off_vm_atoms {
                decoder = decoder.with_vm_arcs(atoms, resources, nodes);
            }
            if let Some(nodes) = nodes {
                decoder = decoder.with_node_table(nodes);
            }
            if let Some(resources) = resources {
                decoder = decoder.with_shared_cold_table(resources);
            }
            inspect(&decoder, root)
        })
    }

    /// Classify the root term, including improper lists and bitstrings.
    #[must_use]
    pub fn kind(&self) -> crate::TermKind {
        self.with_view(|cursor| cursor.kind(cursor.root()))
    }

    /// Read the `true` or `false` atom as a Rust boolean.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        self.decode().ok()
    }

    /// Read a BEAM float.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        self.decode().ok()
    }

    /// Read a local or remote BEAM process identifier.
    #[must_use]
    pub fn as_pid(&self) -> Option<ErlyPid> {
        self.decode().ok()
    }

    /// Borrow a byte-aligned reference-counted binary or copy packed bytes.
    #[must_use]
    pub fn as_bytes_cow(&self) -> Option<std::borrow::Cow<'_, [u8]>> {
        let slab = &self.inner.slab;
        let read = TurnRead::new([&[], &[], &[], &slab.words], &slab.bins);
        let bytes = BinBytes::in_turn(&read, read.brand(slab.root))?;
        Some(crate::term_cursor::BytesView::new(bytes).into_cow())
    }

    /// Read a binary as UTF-8, borrowing when the binary backing allows it.
    #[must_use]
    pub fn as_str_cow(&self) -> Option<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        match self.as_bytes_cow()? {
            Cow::Borrowed(bytes) => std::str::from_utf8(bytes).ok().map(Cow::Borrowed),
            Cow::Owned(bytes) => String::from_utf8(bytes).ok().map(Cow::Owned),
        }
    }

    /// Convert to a value in the Erlang external term format.
    ///
    /// # Errors
    ///
    /// Returns an error if the term has no detached ETF representation.
    pub fn to_etf(&self) -> Result<erly_etf::Term, CoreDecodeError> {
        self.decode()
    }

    /// Detach an external term for typed decoding or inspection.
    ///
    /// # Errors
    ///
    /// Returns an error if the external term cannot be encoded in the detached slab.
    pub fn from_etf(term: &erly_etf::Term) -> Result<Self, CoreEncodeError> {
        Self::encode(term)
    }

    /// Decode this [`OwnedTerm`] into `T` using its retained VM tables (or a bootstrap
    /// atom table for off-VM terms).
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if the term shape does not match `T`.
    pub fn decode<T>(&self) -> Result<T, CoreDecodeError>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.with_decoder(|decoder, word| T::decode_beam(decoder, word))
    }

    /// `term_to_binary(Term, [deterministic])`: atoms as text, map keys in
    /// term order, the smallest integer form, and exact float bits.
    fn canonical_bytes(&self) -> Option<Vec<u8>> {
        let atoms = self.atoms();
        let nodes = self
            .inner
            .nodes
            .as_deref()
            .unwrap_or_else(|| fallback_node_table());
        let local = dreamvm_core_heap::etf_wire::VmIdentity::new(
            atoms,
            self.inner.local_node.as_str(),
            self.inner.creation,
        );
        self.inner.slab.with_turn_read(&[], |read, root| {
            dreamvm_core_heap::etf_wire::encode_etf_v131(
                read,
                root.raw(),
                atoms,
                nodes,
                &local,
                dreamvm_core_heap::etf_wire::EtfEncodeOpts {
                    deterministic: true,
                    local: false,
                },
            )
            .ok()
        })
    }

    /// Decode this [`OwnedTerm`] into `T` supplying explicit VM tables as fallback when
    /// the term was produced without VM `Arc` handles.
    ///
    /// # Errors
    ///
    /// Returns [`CoreDecodeError`] if the term shape does not match `T`.
    pub fn decode_with_tables<T>(
        &self,
        fallback_atoms: &Arc<AtomTable>,
        fallback_resources: Option<&Arc<SharedColdResourceTable>>,
        fallback_nodes: Option<&Arc<NodeIdentityTable>>,
        local_node: &Atom,
        creation: u32,
    ) -> Result<T, CoreDecodeError>
    where
        T: for<'a> BeamDecode<'a>,
    {
        let atoms = self.inner.atoms.as_ref().unwrap_or(fallback_atoms);
        let resources = self.inner.resources.as_ref().or_else(|| {
            self.inner
                .slab
                .cold_refs
                .is_empty()
                .then_some(fallback_resources)
                .flatten()
        });
        let nodes = self.inner.nodes.as_ref().or(fallback_nodes);
        let scratch = TurnByteScratch::new();
        self.inner.slab.with_turn_read(&[], |read, root| {
            let mut dec =
                TurnDecoder::new(read, atoms, &scratch).with_local_node(local_node, creation);
            // A term with its own atom table must not lend it as a VM table:
            // child `OwnedTerm`s would then write its ids into a VM unmapped.
            if !self.inner.off_vm_atoms {
                dec = dec.with_vm_arcs(atoms, resources, nodes);
            }
            if let Some(res) = resources {
                dec = dec.with_shared_cold_table(res.as_ref());
            }
            if let Some(nds) = nodes {
                dec = dec.with_node_table(nds.as_ref());
            }
            T::decode_beam(&dec, root)
        })
    }

    /// Decode this [`OwnedTerm`] into `T`, returning a source-preserving
    /// [`DecodeFailure`] with bounded field/index path and `self.clone()` on failure.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeFailure`] when the term does not match `T`.
    pub fn decode_detailed<T>(&self) -> Result<T, DecodeFailure>
    where
        T: for<'a> BeamDecode<'a>,
    {
        self.with_decoder(|dec, root| match T::decode_beam(dec, root) {
            Ok(val) => Ok(val),
            Err(error) => {
                let (path, observed) = dec.take_err_summary(root, &error);
                Err(DecodeFailure {
                    raw_term: self.clone(),
                    path,
                    observed,
                    error,
                })
            }
        })
    }
}

macro_rules! impl_owned_term_from_infallible {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl From<$ty> for OwnedTerm {
                #[inline]
                fn from(value: $ty) -> Self {
                    Self::encode(&value).expect("infallible scalar/identity encoding into OwnedTerm")
                }
            }
        )+
    };
}

impl_owned_term_from_infallible!(
    bool,
    i8,
    i16,
    i32,
    i64,
    isize,
    i128,
    u8,
    u16,
    u32,
    u64,
    usize,
    u128,
    BigInt,
    String,
    Bytes,
    ByteList,
    ErlyPid,
    ErlyPort,
    ErlyRef,
    (),
);

impl From<Atom> for OwnedTerm {
    #[inline]
    fn from(atom: Atom) -> Self {
        Self::from_atom(atom)
    }
}

impl From<&Atom> for OwnedTerm {
    #[inline]
    fn from(atom: &Atom) -> Self {
        Self::from_atom(atom.clone())
    }
}

impl From<&str> for OwnedTerm {
    #[inline]
    fn from(value: &str) -> Self {
        Self::encode(&value).expect("UTF-8 string encoding into OwnedTerm is infallible")
    }
}

impl From<&String> for OwnedTerm {
    #[inline]
    fn from(value: &String) -> Self {
        Self::from(value.as_str())
    }
}

impl From<std::borrow::Cow<'_, str>> for OwnedTerm {
    #[inline]
    fn from(value: std::borrow::Cow<'_, str>) -> Self {
        Self::from(value.as_ref())
    }
}

impl From<&[u8]> for OwnedTerm {
    #[inline]
    fn from(value: &[u8]) -> Self {
        Self::encode(&value).expect("byte slice encoding into OwnedTerm is infallible")
    }
}

impl<T> From<Vec<T>> for OwnedTerm
where
    OwnedTerm: From<T>,
{
    fn from(values: Vec<T>) -> Self {
        let items: Vec<OwnedTerm> = values.into_iter().map(Self::from).collect();
        Self::encode(&items).expect("OwnedTerm list encoding is infallible")
    }
}

impl<T> From<Option<T>> for OwnedTerm
where
    OwnedTerm: From<T>,
{
    fn from(value: Option<T>) -> Self {
        let mapped: Option<OwnedTerm> = value.map(Self::from);
        Self::encode(&mapped).expect("OwnedTerm option encoding is infallible")
    }
}

macro_rules! impl_owned_term_from_tuples {
    ($(($($idx:tt => $T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T),+> From<($($T,)+)> for OwnedTerm
            where
                $(OwnedTerm: From<$T>),+
            {
                fn from(value: ($($T,)+)) -> Self {
                    let converted = ($(Self::from(value.$idx),)+);
                    Self::encode(&converted).expect("OwnedTerm tuple encoding is infallible")
                }
            }
        )+
    };
}

impl_owned_term_from_tuples!(
    (0 => T0),
    (0 => T0, 1 => T1),
    (0 => T0, 1 => T1, 2 => T2),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7),
);

/// Rewrites a copied term's atoms and node references for the tables it moves to.
trait TermRemap {
    fn atom(&mut self, atom_id: u32) -> Result<RawWord, CoreEncodeError>;

    /// The node slot of an external pid, port, or reference in the new table.
    fn node(&mut self, slot: NodeSlot) -> Result<NodeSlot, CoreEncodeError> {
        Ok(slot)
    }

    /// Destination atom table used to re-sort `FlatMap` compound keys after remapping.
    fn target_atoms(&self) -> Option<&AtomTable> {
        None
    }

    /// Whether `HDR_COLD_HANDLE` entries belong to the destination table and
    /// keep their custody (`false` rewrites them into inert references).
    fn preserve_cold_handles(&self) -> bool {
        true
    }

    /// Destination node slot for the source's local `(node, creation)` when it
    /// differs from the destination's local node identity.
    fn foreign_local_node(&mut self) -> Result<Option<NodeSlot>, CoreEncodeError> {
        Ok(None)
    }

    /// Whether `src_slot` in the source's node table resolves to the destination's
    /// own `(local_node, creation)`, allowing `HDR_EXTERNAL_ID` values to be
    /// internalized back into local immediate/boxed identities.
    fn is_target_local_node(&self, _src_slot: NodeSlot) -> bool {
        false
    }

    /// Destination [`SharedColdResourceTable`] used to reunite an internalized
    /// reference with its live cold handle custody when available.
    fn target_cold_table(&self) -> Option<&SharedColdResourceTable> {
        None
    }
}

impl<F: FnMut(u32) -> Result<RawWord, CoreEncodeError>> TermRemap for F {
    fn atom(&mut self, atom_id: u32) -> Result<RawWord, CoreEncodeError> {
        self(atom_id)
    }
}

/// Moves a term's node references from `from` to `to` by node name and creation.
fn remap_node_slot(
    from: &NodeIdentityTable,
    to: &NodeIdentityTable,
    slot: NodeSlot,
) -> Result<NodeSlot, CoreEncodeError> {
    let (name, creation) = from.resolve(slot).ok_or(CoreEncodeError::SystemLimit)?;
    Ok(to.intern(&name, creation))
}

#[inline]
fn remap_atom_id(remap: &mut dyn TermRemap, atom_id: u32) -> Result<u32, CoreEncodeError> {
    remap
        .atom(atom_id)?
        .as_atom()
        .ok_or(CoreEncodeError::SystemLimit)
}

fn remap_boxed_metadata(
    owner: &mut RegionOwner,
    pos: usize,
    remap: &mut dyn TermRemap,
) -> Result<(), CoreEncodeError> {
    let raw_hdr = owner.young[pos].0;
    let hdr = HeaderWord(raw_hdr);
    match raw_hdr & HDR_SUBTAG_MASK {
        HDR_EXTERNAL_ID => {
            let slot = remap.node(NodeSlot(hdr.payload() as u32))?;
            owner.young[pos] = RawWord(
                HeaderWord::new(HeaderSubtag::ExternalId, hdr.flags(), u64::from(slot.0)).0,
            );
        }
        HDR_NATIVE_REC => {
            let packed = owner
                .young
                .get(pos + 1)
                .ok_or(CoreEncodeError::SystemLimit)?
                .0;
            let module_atom = remap_atom_id(remap, (packed >> 32) as u32)?;
            let name_atom = remap_atom_id(remap, packed as u32)?;
            owner.young[pos + 1] = RawWord((u64::from(module_atom) << 32) | u64::from(name_atom));
        }
        HDR_CLOSURE => {
            let flags = hdr.flags();
            let packed = owner
                .young
                .get(pos + 1)
                .ok_or(CoreEncodeError::SystemLimit)?
                .0;
            if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                let module_atom = remap_atom_id(remap, (packed >> 32) as u32)?;
                let function_atom = remap_atom_id(remap, packed as u32)?;
                owner.young[pos + 1] =
                    RawWord((u64::from(module_atom) << 32) | u64::from(function_atom));
            } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
                let module_atom = remap_atom_id(remap, (packed >> 32) as u32)?;
                owner.young[pos + 1] =
                    RawWord((u64::from(module_atom) << 32) | (packed & 0xFFFF_FFFF));
            } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 || (flags & CLOSURE_FLAG_HAS_MOD_ID) == 0
            {
                let module_atom = remap_atom_id(remap, packed as u32)?;
                owner.young[pos + 1] =
                    RawWord((packed & 0xFFFF_FFFF_0000_0000) | u64::from(module_atom));
            }
        }
        _ => {}
    }
    Ok(())
}

/// `src` is the pointer being copied, which the memo is keyed by.
enum RemapStep {
    Copy(RawWord),
    FinishCons {
        src: RawWord,
    },
    FinishBoxed {
        src: RawWord,
        tag: u64,
        layout: HeaderLayout,
    },
    FinishHamt {
        src: RawWord,
        pair_count: usize,
    },
}

fn copy_turn_read_to_slab_remapped(
    read: &TurnRead<'_, '_>,
    root: RawWord,
    cold_table: Option<&SharedColdResourceTable>,
    remap: &mut dyn TermRemap,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    let mut owner = RegionOwner::with_capacity(32, 8);
    let mut memo: HashMap<u64, RawWord> = HashMap::new();
    let mut vals: Vec<RawWord> = Vec::with_capacity(32);
    let mut work: Vec<RemapStep> = Vec::with_capacity(32);
    work.push(RemapStep::Copy(root));

    let push_boxed = |owner: &mut RegionOwner, words: &[RawWord]| -> RawWord {
        owner.reserve_young(words.len());
        let dst = owner.young_top;
        owner.young[dst..dst + words.len()].copy_from_slice(words);
        owner.young_top = dst + words.len();
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, dst)
    };

    let copy_boxed_words = |src: RawWord,
                            tag: u64,
                            layout: HeaderLayout,
                            traced_override: Option<&[RawWord]>,
                            owner: &mut RegionOwner,
                            remap: &mut dyn TermRemap|
     -> Result<RawWord, CoreEncodeError> {
        let obj = read
            .object_slice(src, tag)
            .and_then(|words| words.get(..layout.total_words))
            .ok_or(CoreEncodeError::SystemLimit)?;
        let hdr = obj[0].0;
        let subtag = hdr & HDR_SUBTAG_MASK;
        if subtag == HDR_COLD_HANDLE {
            if !remap.preserve_cold_handles() {
                let word1 = obj.get(1).ok_or(CoreEncodeError::SystemLimit)?.0;
                let numbers = local_ref_wire_numbers(hdr, word1);
                if let Some(slot) = remap.foreign_local_node()? {
                    let ext = external_ref_words(slot, &numbers)
                        .map_err(|_| CoreEncodeError::SystemLimit)?;
                    return Ok(push_boxed(owner, ext.as_words()));
                }
                let (payload, ref_word1) =
                    local_ref_from_numbers(numbers).ok_or(CoreEncodeError::SystemLimit)?;
                let words = [
                    RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, payload).0),
                    RawWord(ref_word1),
                ];
                return Ok(push_boxed(owner, &words));
            }
            if let Some(table) = cold_table
                && let Some(cold) = decode_cold_handle(obj).and_then(|id| table.custody(id))
            {
                owner.cold.insert(cold);
            }
        } else if subtag == HDR_LOCAL_REF {
            if let Some(slot) = remap.foreign_local_node()? {
                let word1 = obj.get(1).ok_or(CoreEncodeError::SystemLimit)?.0;
                let numbers = local_ref_wire_numbers(hdr, word1);
                let ext =
                    external_ref_words(slot, &numbers).map_err(|_| CoreEncodeError::SystemLimit)?;
                return Ok(push_boxed(owner, ext.as_words()));
            }
        } else if subtag == HDR_EXTERNAL_ID {
            let kind = HeaderWord(hdr).flags() & 0b11;
            match kind {
                EXT_ID_KIND_PID => {
                    let slot = NodeSlot(HeaderWord(hdr).payload() as u32);
                    let w1 = obj.get(1).ok_or(CoreEncodeError::SystemLimit)?.0;
                    if remap.is_target_local_node(slot)
                        && let Some(local_w) =
                            RawWord::local_pid_from_numbers(w1 as u32, (w1 >> 32) as u32)
                    {
                        return Ok(local_w);
                    }
                }
                EXT_ID_KIND_PORT => {
                    let slot = NodeSlot(HeaderWord(hdr).payload() as u32);
                    let w1 = obj.get(1).ok_or(CoreEncodeError::SystemLimit)?.0;
                    if remap.is_target_local_node(slot)
                        && let Some(local_w) = RawWord::port_from_number(w1)
                    {
                        return Ok(local_w);
                    }
                }
                EXT_ID_KIND_REF => {
                    let (slot, ids, len) =
                        external_ref_parts(obj).ok_or(CoreEncodeError::SystemLimit)?;
                    if remap.is_target_local_node(slot) && len <= 3 {
                        let numbers = [
                            ids.first().copied().unwrap_or(0),
                            ids.get(1).copied().unwrap_or(0),
                            ids.get(2).copied().unwrap_or(0),
                        ];
                        let from = owner.young_top;
                        let target_cold = remap.target_cold_table();
                        if let Some((Some(mut local_w), ov)) = owner.with_heap_mut(|h| {
                            dreamvm_core_heap::etf_wire::alloc_local_ref_from_numbers(
                                h,
                                numbers,
                                target_cold,
                            )
                        }) {
                            if let Some(overflow) = ov {
                                owner.absorb_overflow(
                                    overflow,
                                    from,
                                    core::slice::from_mut(&mut local_w),
                                );
                            }
                            return Ok(local_w);
                        }
                    }
                    let new_slot = remap.node(slot)?;
                    let ext = external_ref_words(new_slot, &ids[..len])
                        .map_err(|_| CoreEncodeError::SystemLimit)?;
                    return Ok(push_boxed(owner, ext.as_words()));
                }
                _ => {}
            }
        }
        owner.reserve_young(layout.total_words);
        let dst = owner.young_top;
        owner.young[dst..dst + layout.total_words].copy_from_slice(obj);
        owner.young_top = dst + layout.total_words;
        if layout.marks_refc_bin {
            let byte_len = RawWord::header_payload(hdr);
            let src_bin_id = obj.get(1).ok_or(CoreEncodeError::SystemLimit)?.0 as u32;
            let new_bin_id = match shared_exact_backing(read.bins(), src_bin_id, byte_len) {
                Some(shared) => owner.bins.alloc_shared_arc(shared),
                None => {
                    let bytes = read
                        .bins()
                        .get_slice(src_bin_id, byte_len)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    owner.bins.alloc_shared_bytes(bytes)
                }
            };
            owner.young[dst + 1] = RawWord(u64::from(new_bin_id));
        }
        if let Some(traced) = traced_override {
            owner.young[dst + layout.traced_start..dst + layout.traced_end].copy_from_slice(traced);
        }
        remap_boxed_metadata(owner, dst, remap)?;
        Ok(RawWord::direct(tag, SPACE_YOUNG, dst))
    };

    while let Some(step) = work.pop() {
        match step {
            RemapStep::Copy(w) => {
                let Some(tag) = pointer_tag(w) else {
                    let out = if let Some(atom_id) = w.as_atom() {
                        remap.atom(atom_id)?
                    } else if let Some(parts) = raw_word_to_local_pid(w) {
                        if let Some(slot) = remap.foreign_local_node()? {
                            let words = [
                                RawWord(
                                    HeaderWord::new(
                                        HeaderSubtag::ExternalId,
                                        EXT_ID_KIND_PID,
                                        u64::from(slot.0),
                                    )
                                    .0,
                                ),
                                RawWord(
                                    (u64::from(parts.packed_serial()) << 32)
                                        | u64::from(parts.local_id()),
                                ),
                            ];
                            push_boxed(&mut owner, &words)
                        } else {
                            w
                        }
                    } else if let Some(parts) = raw_word_to_local_port(w) {
                        if let Some(slot) = remap.foreign_local_node()? {
                            let words = [
                                RawWord(
                                    HeaderWord::new(
                                        HeaderSubtag::ExternalId,
                                        EXT_ID_KIND_PORT,
                                        u64::from(slot.0),
                                    )
                                    .0,
                                ),
                                RawWord(parts.packed_port_id()),
                            ];
                            push_boxed(&mut owner, &words)
                        } else {
                            w
                        }
                    } else {
                        w
                    };
                    vals.push(out);
                    continue;
                };
                if let Some(&existing) = memo.get(&w.0) {
                    vals.push(existing);
                    continue;
                }
                if tag == TAG_CONS {
                    let [head, tail] = read.cons_pair(w).ok_or(CoreEncodeError::SystemLimit)?;
                    work.push(RemapStep::FinishCons { src: w });
                    work.push(RemapStep::Copy(tail));
                    work.push(RemapStep::Copy(head));
                    continue;
                }
                let obj = read
                    .object_slice(w, tag)
                    .ok_or(CoreEncodeError::SystemLimit)?;
                let hdr = obj.first().ok_or(CoreEncodeError::SystemLimit)?.0;
                if matches!(hdr & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE) {
                    let pairs = collect_map_pairs_iter(&read.objects(), w)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    work.push(RemapStep::FinishHamt {
                        src: w,
                        pair_count: pairs.len(),
                    });
                    for &(k, v) in pairs.iter().rev() {
                        work.push(RemapStep::Copy(v));
                        work.push(RemapStep::Copy(k));
                    }
                    continue;
                }
                let layout = decode_header_layout(hdr).ok_or(CoreEncodeError::SystemLimit)?;
                if layout.traced_end == layout.traced_start {
                    let new_w = copy_boxed_words(w, tag, layout, None, &mut owner, remap)?;
                    memo.insert(w.0, new_w);
                    vals.push(new_w);
                } else {
                    let children = obj
                        .get(layout.traced_start..layout.traced_end)
                        .ok_or(CoreEncodeError::SystemLimit)?;
                    work.push(RemapStep::FinishBoxed {
                        src: w,
                        tag,
                        layout,
                    });
                    for &child in children.iter().rev() {
                        work.push(RemapStep::Copy(child));
                    }
                }
            }
            RemapStep::FinishCons { src } => {
                let tl = vals.pop().ok_or(CoreEncodeError::SystemLimit)?;
                let hd = vals.pop().ok_or(CoreEncodeError::SystemLimit)?;
                owner.reserve_young(2);
                let dst = owner.young_top;
                owner.young[dst] = hd;
                owner.young[dst + 1] = tl;
                owner.young_top = dst + 2;
                let new_w = RawWord::direct(TAG_CONS, SPACE_YOUNG, dst);
                memo.insert(src.0, new_w);
                vals.push(new_w);
            }
            RemapStep::FinishBoxed { src, tag, layout } => {
                let count = layout.traced_end - layout.traced_start;
                let base = vals
                    .len()
                    .checked_sub(count)
                    .ok_or(CoreEncodeError::SystemLimit)?;
                let new_w =
                    copy_boxed_words(src, tag, layout, Some(&vals[base..]), &mut owner, remap)?;
                vals.truncate(base);
                memo.insert(src.0, new_w);
                vals.push(new_w);
            }
            RemapStep::FinishHamt { src, pair_count } => {
                let word_count = pair_count
                    .checked_mul(2)
                    .ok_or(CoreEncodeError::SystemLimit)?;
                let base = vals
                    .len()
                    .checked_sub(word_count)
                    .ok_or(CoreEncodeError::SystemLimit)?;
                let mut remapped_pairs = Vec::with_capacity(pair_count);
                for &[k, v] in vals[base..].as_chunks::<2>().0 {
                    remapped_pairs.push((k, v));
                }
                vals.truncate(base);
                let from = owner.young_top;
                let target_atoms = remap.target_atoms();
                let (res, ov) = owner
                    .with_heap_mut(|h| {
                        if remapped_pairs.len() <= MAX_FLATMAP_ARITY {
                            alloc_flatmap_pairs_with_atoms_raw(h, target_atoms, &remapped_pairs)
                                .map_err(|_| CoreEncodeError::SystemLimit)
                        } else {
                            let mut map = alloc_empty_hamt_raw(h);
                            for &(k, v) in &remapped_pairs {
                                map = hamt_insert_raw(h, target_atoms, map, k, v)
                                    .map_err(|_| CoreEncodeError::SystemLimit)?;
                            }
                            Ok(map)
                        }
                    })
                    .ok_or(CoreEncodeError::SystemLimit)?;
                let mut new_w = res?;
                if let Some(overflow) = ov {
                    owner.absorb_overflow(overflow, from, core::slice::from_mut(&mut new_w));
                }
                memo.insert(src.0, new_w);
                vals.push(new_w);
            }
        }
    }

    let dst_root = vals.pop().ok_or(CoreEncodeError::SystemLimit)?;
    owner_into_detached_slab(owner, dst_root)
}

/// Copies `root` out of a read-only view into a self-contained slab. A `TurnRead` carries no
/// custody, so the slab takes custody of each live cold handle from `cold_table`.
fn copy_turn_read_to_slab(
    read: &TurnRead<'_, '_>,
    root: RawWord,
    cold_table: Option<&SharedColdResourceTable>,
    mut remap: Option<&mut dyn TermRemap>,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    if pointer_tag(root).is_none() {
        if let Some(remap) = remap.as_mut()
            && (raw_word_to_local_pid(root).is_some() || raw_word_to_local_port(root).is_some())
            && remap.foreign_local_node()?.is_some()
        {
            return copy_turn_read_to_slab_remapped(read, root, cold_table, *remap);
        }
        let mut owner = RegionOwner::with_capacity(32, 8);
        let final_root = if let (Some(atom_id), Some(remap)) = (root.as_atom(), remap.as_mut()) {
            remap.atom(atom_id)?
        } else {
            root
        };
        return owner
            .with_heap_mut(|h| DetachedTermSlab::from_heap(h, final_root).ok())
            .and_then(|(opt, _)| opt)
            .ok_or(CoreEncodeError::SystemLimit);
    }
    if let Some(remap) = remap {
        return copy_turn_read_to_slab_remapped(read, root, cold_table, remap);
    }

    let mut owner = RegionOwner::with_capacity(32, 8);
    let mut memo: HashMap<u64, RawWord> = HashMap::new();
    let mut fixup_ranges: Vec<(usize, usize)> = Vec::new();

    let alloc_shallow = |w: RawWord,
                         owner: &mut RegionOwner,
                         memo: &mut HashMap<u64, RawWord>,
                         fixup_ranges: &mut Vec<(usize, usize)>|
     -> Result<RawWord, CoreEncodeError> {
        let Some(tag) = pointer_tag(w) else {
            return Ok(w);
        };
        if let Some(&existing) = memo.get(&w.0) {
            return Ok(existing);
        }
        if tag == TAG_CONS {
            let pair = read.cons_pair(w).ok_or(CoreEncodeError::SystemLimit)?;
            owner.reserve_young(2);
            let dst = owner.young_top;
            owner.young[dst] = pair[0];
            owner.young[dst + 1] = pair[1];
            owner.young_top = dst + 2;
            let new_w = RawWord::direct(TAG_CONS, dreamvm_core_word::SPACE_YOUNG, dst);
            memo.insert(w.0, new_w);
            fixup_ranges.push((dst, 2));
            Ok(new_w)
        } else {
            let obj = read
                .object_slice(w, tag)
                .ok_or(CoreEncodeError::SystemLimit)?;
            let hdr = obj.first().ok_or(CoreEncodeError::SystemLimit)?.0;
            let layout = decode_header_layout(hdr).ok_or(CoreEncodeError::SystemLimit)?;
            let obj = obj
                .get(..layout.total_words)
                .ok_or(CoreEncodeError::SystemLimit)?;
            if let Some(table) = cold_table
                && let Some(cold) = decode_cold_handle(obj).and_then(|id| table.custody(id))
            {
                owner.cold.insert(cold);
            }
            owner.reserve_young(layout.total_words);
            let dst = owner.young_top;
            owner.young[dst..dst + layout.total_words].copy_from_slice(obj);
            owner.young_top = dst + layout.total_words;
            if layout.marks_refc_bin {
                let byte_len = RawWord::header_payload(hdr);
                let src_bin_id = obj.get(1).ok_or(CoreEncodeError::SystemLimit)?.0 as u32;
                let new_bin_id = match shared_exact_backing(read.bins(), src_bin_id, byte_len) {
                    Some(shared) => owner.bins.alloc_shared_arc(shared),
                    None => {
                        let bytes = read
                            .bins()
                            .get_slice(src_bin_id, byte_len)
                            .ok_or(CoreEncodeError::SystemLimit)?;
                        owner.bins.alloc_shared_bytes(bytes)
                    }
                };
                owner.young[dst + 1] = RawWord(u64::from(new_bin_id));
            }
            let new_w = RawWord::direct(tag, dreamvm_core_word::SPACE_YOUNG, dst);
            memo.insert(w.0, new_w);
            if layout.traced_end > layout.traced_start {
                fixup_ranges.push((
                    dst + layout.traced_start,
                    layout.traced_end - layout.traced_start,
                ));
            }
            Ok(new_w)
        }
    };

    let dst_root = alloc_shallow(root, &mut owner, &mut memo, &mut fixup_ranges)?;
    let mut cursor = 0;
    while cursor < fixup_ranges.len() {
        let (start, count) = fixup_ranges[cursor];
        cursor += 1;
        for pos in start..start + count {
            let child = owner.young[pos];
            owner.young[pos] = alloc_shallow(child, &mut owner, &mut memo, &mut fixup_ranges)?;
        }
    }

    owner_into_detached_slab(owner, dst_root)
}

/// Clone the source binary's shared immutable backing when it exactly covers
/// `byte_len`, so a detached copy reuses the source allocation instead of
/// re-copying its bytes. `None` for writable buffers, which a writer may still
/// mutate, and for non-exact sub-ranges.
fn shared_exact_backing(
    bins: &OffHeapBinTable,
    bin_id: u32,
    byte_len: usize,
) -> Option<Arc<TrackedBinBox>> {
    match bins.slots.get(bin_id as usize)?.backing.as_ref()? {
        BinBacking::Shared(arc) if byte_len == arc.len() => Some(Arc::clone(arc)),
        _ => None,
    }
}

/// Copies a decoded term into its own atom table and the codec's node table.
struct DecodeRemap<'a> {
    /// The decoder's atom table and the term's own.
    atoms: Option<(&'a AtomTable, &'a AtomTable)>,
    /// The decoder's node table, when node slots move to the codec's.
    nodes: Option<&'a NodeIdentityTable>,
    /// Whether `HDR_COLD_HANDLE` entries are backed by a shared cold table.
    preserve_cold: bool,
}

impl TermRemap for DecodeRemap<'_> {
    fn atom(&mut self, atom_id: u32) -> Result<RawWord, CoreEncodeError> {
        let Some((from, to)) = self.atoms else {
            return Ok(RawWord::atom(atom_id));
        };
        let name = from.resolve(atom_id).ok_or(CoreEncodeError::SystemLimit)?;
        Ok(RawWord::atom(to.intern(&name)))
    }

    fn node(&mut self, slot: NodeSlot) -> Result<NodeSlot, CoreEncodeError> {
        match self.nodes {
            Some(from) => remap_node_slot(from, fallback_node_table(), slot),
            None => Ok(slot),
        }
    }

    fn target_atoms(&self) -> Option<&AtomTable> {
        self.atoms.map(|(_, to)| to)
    }

    fn preserve_cold_handles(&self) -> bool {
        self.preserve_cold
    }
}

/// Writes an [`OwnedTerm`] into a sink whose atom, node, resource, or local
/// node identity differs from the term's own.
struct SinkRemap<'a, S> {
    sink: &'a mut S,
    /// The term's own atom table, when its atom ids are not the sink's.
    atoms: Option<&'a AtomTable>,
    /// The term's source node table.
    src_nodes: &'a NodeIdentityTable,
    /// Whether `src_nodes` differs from `sink.node_table()`.
    remap_nodes: bool,
    /// Whether `HDR_COLD_HANDLE` entries belong to `sink`'s resource table.
    same_resources: bool,
    /// Source `(local_node, creation)` when it differs from `sink`'s local node.
    foreign_local: Option<(&'a str, u32)>,
    foreign_local_slot: Option<NodeSlot>,
}

impl<S: TermSink> TermRemap for SinkRemap<'_, S> {
    fn atom(&mut self, atom_id: u32) -> Result<RawWord, CoreEncodeError> {
        let Some(atoms) = self.atoms else {
            return Ok(RawWord::atom(atom_id));
        };
        let name = atoms.resolve(atom_id).ok_or(CoreEncodeError::SystemLimit)?;
        self.sink.intern_atom_str(&name)
    }

    fn node(&mut self, slot: NodeSlot) -> Result<NodeSlot, CoreEncodeError> {
        if self.remap_nodes {
            remap_node_slot(self.src_nodes, self.sink.node_table(), slot)
        } else {
            Ok(slot)
        }
    }

    fn target_atoms(&self) -> Option<&AtomTable> {
        Some(self.sink.atoms())
    }

    fn preserve_cold_handles(&self) -> bool {
        self.same_resources
    }

    fn foreign_local_node(&mut self) -> Result<Option<NodeSlot>, CoreEncodeError> {
        let Some((name, creation)) = self.foreign_local else {
            return Ok(None);
        };
        if let Some(slot) = self.foreign_local_slot {
            return Ok(Some(slot));
        }
        let slot = self.sink.node_table().intern(name, creation);
        self.foreign_local_slot = Some(slot);
        Ok(Some(slot))
    }

    fn is_target_local_node(&self, src_slot: NodeSlot) -> bool {
        self.src_nodes
            .resolve(src_slot)
            .is_some_and(|(name, creation)| {
                name == self.sink.local_node_str() && creation == self.sink.local_creation()
            })
    }

    fn target_cold_table(&self) -> Option<&SharedColdResourceTable> {
        self.sink.shared_cold_table()
    }
}

fn write_remapped_immediate<S: TermSink>(
    slab: &DetachedTermSlab,
    atoms: Option<&AtomTable>,
    foreign_local: Option<(&str, u32)>,
    sink: &mut S,
) -> Result<RawWord, CoreEncodeError> {
    if let (Some(atoms), Some(atom_id)) = (atoms, slab.root.as_atom()) {
        let name = atoms.resolve(atom_id).ok_or(CoreEncodeError::SystemLimit)?;
        return sink.intern_atom_str(&name);
    }
    if let Some((src_node, src_creation)) = foreign_local {
        if let Some(parts) = raw_word_to_local_pid(slab.root) {
            let slot = sink.node_table().intern(src_node, src_creation);
            let words = [
                RawWord(
                    HeaderWord::new(HeaderSubtag::ExternalId, EXT_ID_KIND_PID, u64::from(slot.0)).0,
                ),
                RawWord((u64::from(parts.packed_serial()) << 32) | u64::from(parts.local_id())),
            ];
            return sink.write_boxed_words(&words);
        }
        if let Some(parts) = raw_word_to_local_port(slab.root) {
            let slot = sink.node_table().intern(src_node, src_creation);
            let words = [
                RawWord(
                    HeaderWord::new(
                        HeaderSubtag::ExternalId,
                        EXT_ID_KIND_PORT,
                        u64::from(slot.0),
                    )
                    .0,
                ),
                RawWord(parts.packed_port_id()),
            ];
            return sink.write_boxed_words(&words);
        }
    }
    sink.write_detached_slab(slab)
}

/// Materialize a `SPACE_DETACHED` [`DetachedTermSlab`] whose atoms, node slots,
/// and resource handles came from `(src_atoms, src_atoms.node_table(), src_resources)`
/// into `sink`, remapping atom IDs, `FlatMap` key order, external `NodeSlot`s,
/// local identities, and foreign `HDR_COLD_HANDLE`s whenever the tables or local
/// node identity differ from `sink`.
pub(crate) fn write_foreign_slab_to_sink<S: TermSink>(
    slab: &DetachedTermSlab,
    src_atoms: &AtomTable,
    src_resources: &SharedColdResourceTable,
    sink: &mut S,
) -> Result<RawWord, CoreEncodeError> {
    let src_nodes = src_atoms
        .node_table()
        .unwrap_or_else(|| fallback_node_table());
    let remap_nodes = !core::ptr::eq(src_nodes, sink.node_table());
    let atoms = (!core::ptr::eq(src_atoms, sink.atoms())).then_some(src_atoms);
    let same_resources = sink.shared_cold_table_id() == Some(src_resources.table_id());
    let (src_local_node, src_local_creation) = src_nodes
        .local()
        .unwrap_or_else(|| ("nonode@nohost".to_owned(), 0));
    let foreign_local = (src_local_node != sink.local_node_str()
        || src_local_creation != sink.local_creation())
    .then_some((src_local_node.as_str(), src_local_creation));
    if atoms.is_none() && !remap_nodes && same_resources && foreign_local.is_none() {
        return sink.write_detached_slab(slab);
    }
    if slab.words.is_empty() {
        return write_remapped_immediate(slab, atoms, foreign_local, sink);
    }
    let remapped = slab.with_turn_read(&[], |read, root| {
        let mut remap = SinkRemap {
            sink: &mut *sink,
            atoms,
            src_nodes,
            remap_nodes,
            same_resources,
            foreign_local,
            foreign_local_slot: None,
        };
        copy_turn_read_to_slab(
            read,
            root.raw(),
            same_resources.then_some(src_resources),
            Some(&mut remap),
        )
    })?;
    sink.write_detached_slab(&remapped)
}

fn slab_has_resources(slab: &DetachedTermSlab) -> bool {
    slab.cold_refs
        .iter()
        .any(|cold| cold.id().kind == ColdKind::Resource)
}

impl BeamEncode for OwnedTerm {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        if sink.rejects_detached_resources() && slab_has_resources(&self.inner.slab) {
            return Err(CoreEncodeError::MissingResourceTable);
        }
        // A term without its own node table keeps its node slots in the codec's.
        let own_nodes = self
            .inner
            .nodes
            .as_deref()
            .unwrap_or_else(|| fallback_node_table());
        let remap_nodes = !core::ptr::eq(own_nodes, sink.node_table());
        let atoms = self
            .inner
            .atoms
            .as_deref()
            .filter(|own| !core::ptr::eq(*own, sink.atoms()));
        let same_resources = match (self.inner.resources.as_deref(), sink.shared_cold_table_id()) {
            (Some(src), Some(dst_id)) => src.table_id() == dst_id,
            (None, None) => self.inner.slab.cold_refs.is_empty(),
            _ => false,
        };
        let foreign_local = (self.inner.local_node.as_str() != sink.local_node_str()
            || self.inner.creation != sink.local_creation())
        .then_some((self.inner.local_node.as_str(), self.inner.creation));
        if atoms.is_none() && !remap_nodes && same_resources && foreign_local.is_none() {
            return sink.write_detached_slab(&self.inner.slab);
        }
        if self.inner.slab.words.is_empty() {
            return write_remapped_immediate(&self.inner.slab, atoms, foreign_local, sink);
        }
        let remapped = self.inner.slab.with_turn_read(&[], |read, root| {
            let mut remap = SinkRemap {
                sink: &mut *sink,
                atoms,
                src_nodes: own_nodes,
                remap_nodes,
                same_resources,
                foreign_local,
                foreign_local_slot: None,
            };
            copy_turn_read_to_slab(
                read,
                root.raw(),
                same_resources
                    .then_some(self.inner.resources.as_deref())
                    .flatten(),
                Some(&mut remap),
            )
        })?;
        sink.write_detached_slab(&remapped)
    }
}

/// Copies the term out of the turn into a self-contained [`OwnedTerm`].
///
/// A resource handle in the term is copied as an identity. The copy keeps the live resource
/// reachable only when the decoder had a resource table to take custody from; without one,
/// the copied handle names a resource it can no longer reach.
impl<'a> BeamDecode<'a> for OwnedTerm {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let root_atom_cache = word
            .as_atom()
            .and_then(|id| dec.atoms.resolve(id))
            .and_then(|s| Atom::from_utf8(s.as_bytes()).ok());
        let (local_node, creation) = dec.effective_local_node();
        let system_limit = |_| CoreDecodeError::WrongType {
            expected: "valid term",
            actual: "system_limit",
        };
        // Atom ids only mean something next to the table that issued them. A
        // decoder without the VM's `Arc<AtomTable>` cannot lend that table to
        // the term, so the term carries its own table, as `OwnedTerm::encode`
        // does.
        // Without the decoder's `Arc` node table, node slots move to the codec's.
        let to_fallback_nodes =
            dec.nodes_arc.is_none() && !core::ptr::eq(dec.effective_nodes(), fallback_node_table());
        let nodes = to_fallback_nodes.then(|| dec.effective_nodes());
        let shared_cold = dec.shared_cold_table();
        let preserve_cold = shared_cold.is_some();
        let resources = dec
            .resources_arc
            .cloned()
            .or_else(|| shared_cold.map(|t| Arc::new(t.clone())));
        let (slab, atoms, off_vm_atoms) = match dec.atoms_arc {
            Some(atoms) => {
                let mut remap = DecodeRemap {
                    atoms: None,
                    nodes,
                    preserve_cold,
                };
                let remap =
                    (nodes.is_some() || !preserve_cold).then_some(&mut remap as &mut dyn TermRemap);
                (
                    copy_turn_read_to_slab(dec.read, word.raw(), shared_cold, remap)
                        .map_err(system_limit)?,
                    Arc::clone(atoms),
                    false,
                )
            }
            None => {
                let own = Arc::new(AtomTable::with_bootstrap());
                let mut remap = DecodeRemap {
                    atoms: Some((dec.atoms, &own)),
                    nodes,
                    preserve_cold,
                };
                let slab =
                    copy_turn_read_to_slab(dec.read, word.raw(), shared_cold, Some(&mut remap))
                        .map_err(system_limit)?;
                (slab, own, true)
            }
        };
        Ok(Self {
            inner: Arc::new(OwnedTermInner {
                slab,
                atoms: Some(atoms),
                resources,
                nodes: dec.nodes_arc.cloned(),
                local_node: local_node.clone(),
                creation,
                off_vm_atoms,
                root_atom_cache,
            }),
        })
    }
}

impl<T: ResourceState> BeamEncode for CoreResource<T> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        sink.write_cold_resource(
            |tbl| self.alloc_in_cold_table(tbl),
            |shared| self.shared_cold_ref(shared),
        )
    }
}

impl<'a, T: ResourceState> BeamDecode<'a> for CoreResource<T> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let id = dec
            .read
            .object_slice(word.raw(), TAG_BOXED)
            .and_then(decode_cold_handle)
            .ok_or_else(|| CoreDecodeError::WrongType {
                expected: "resource",
                actual: describe_word_kind(dec.read, word),
            })?;
        match dec.resources {
            ColdTableRef::Borrowed(tbl) => Ok(CoreResource::<T>::from_cold_table(tbl, id)?),
            ColdTableRef::Shared(tbl) => Ok(CoreResource::<T>::from_shared_cold_table(tbl, id)?),
            ColdTableRef::None => Err(CoreDecodeError::MissingResourceTable),
        }
    }
}

impl<T: BeamEncode> BeamEncode for Option<T> {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Some(v) => v.encode_beam(sink),
            None => sink.intern_cached_atom(&ATOM_NIL_CACHE),
        }
    }
}

impl<'a, T: BeamDecode<'a>> BeamDecode<'a> for Option<T> {
    #[inline]
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        if let Some(atom_id) = word.as_atom()
            && ATOM_NIL_CACHE.lookup_existing(dec.atoms, dec.vm_atom_domain) == Some(atom_id)
        {
            return Ok(None);
        }
        T::decode_beam(dec, word).map(Some)
    }
}

impl<T: BeamEncode, E: BeamEncode> BeamEncode for Result<T, E> {
    #[inline]
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Ok(v) => {
                let tag = sink.intern_cached_atom(&ATOM_OK_CACHE)?;
                let val = v.encode_beam(sink)?;
                sink.write_tuple(&[tag, val])
            }
            Err(e) => {
                let tag = sink.intern_cached_atom(&ATOM_ERROR_CACHE)?;
                let err = e.encode_beam(sink)?;
                sink.write_tuple(&[tag, err])
            }
        }
    }
}

impl<'a, T: BeamDecode<'a>, E: BeamDecode<'a>> BeamDecode<'a> for Result<T, E> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        if dec.read.tuple_arity(word) != Some(2) {
            return Err(CoreDecodeError::WrongType {
                expected: "{ok, V} or {error, E}",
                actual: describe_word_kind(dec.read, word),
            });
        }
        let tag = tuple_element(dec.read, word, 1)?;
        let payload = tuple_element(dec.read, word, 2)?;
        match tag.as_atom() {
            Some(ATOM_OK) => {
                Ok(Ok(T::decode_beam(dec, payload)
                    .map_err(|e| dec.record_index_err(1, payload, e))?))
            }
            Some(ATOM_ERROR) => {
                Ok(Err(E::decode_beam(dec, payload)
                    .map_err(|e| dec.record_index_err(1, payload, e))?))
            }
            _ => Err(CoreDecodeError::WrongType {
                expected: "{ok, V} or {error, E}",
                actual: "2-tuple with unknown tag",
            }),
        }
    }
}

impl<T: BeamEncode> BeamEncode for Vec<T> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut encoded = Vec::with_capacity(self.len());
        for item in self {
            encoded.push(item.encode_beam(sink)?);
        }
        let mut acc = RawWord::nil();
        for w in encoded.into_iter().rev() {
            acc = sink.write_cons(w, acc)?;
        }
        Ok(acc)
    }
}

impl<'a, T: BeamDecode<'a>> BeamDecode<'a> for Vec<T> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        let mut out = Vec::new();
        let mut cur = word;
        let mut idx = 0usize;
        while let Some((head, tail)) = dec.read.as_cons(cur) {
            out.push(T::decode_beam(dec, head).map_err(|e| dec.record_index_err(idx, head, e))?);
            cur = tail;
            idx += 1;
        }
        if !cur.raw().is_nil() {
            return Err(CoreDecodeError::WrongType {
                expected: "proper list",
                actual: describe_word_kind(dec.read, cur),
            });
        }
        Ok(out)
    }
}

impl<T: BeamEncode, const N: usize> BeamEncode for [T; N] {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut encoded = [RawWord(0); N];
        for (slot, item) in encoded.iter_mut().zip(self.iter()) {
            *slot = item.encode_beam(sink)?;
        }
        let mut acc = RawWord::nil();
        for &w in encoded.iter().rev() {
            acc = sink.write_cons(w, acc)?;
        }
        Ok(acc)
    }
}

impl<'a, T: BeamDecode<'a>, const N: usize> BeamDecode<'a> for [T; N] {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        // Single-pass bounded decode: decode at most `N` elements, then walk any
        // remaining spine to preserve improper-list precedence before reporting a
        // fixed-length mismatch.
        let mut out = Vec::with_capacity(N);
        let mut cur = word;
        let mut overflow = false;
        while let Some((head, tail)) = dec.read.as_cons(cur) {
            if out.len() < N {
                let idx = out.len();
                out.push(
                    T::decode_beam(dec, head).map_err(|e| dec.record_index_err(idx, head, e))?,
                );
            } else {
                overflow = true;
            }
            cur = tail;
        }
        if !cur.raw().is_nil() {
            return Err(CoreDecodeError::WrongType {
                expected: "proper list",
                actual: describe_word_kind(dec.read, cur),
            });
        }
        if overflow || out.len() != N {
            return Err(CoreDecodeError::WrongType {
                expected: "fixed-length list",
                actual: "list of different length",
            });
        }
        Ok(out.try_into().unwrap_or_else(|_| unreachable!()))
    }
}

/// Two distinct map keys decoded to the same Rust key (as the native unit's two wire forms
/// do), so keeping either value would silently drop an association.
const COLLIDING_KEYS: CoreDecodeError = CoreDecodeError::WrongType {
    expected: "map keys distinct after decoding",
    actual: "map keys that decode equal",
};

impl<K: BeamEncode, V: BeamEncode, H: BuildHasher> BeamEncode for HashMap<K, V, H> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut pairs = Vec::with_capacity(self.len());
        for (k, v) in self {
            pairs.push((k.encode_beam(sink)?, v.encode_beam(sink)?));
        }
        sink.write_map_pairs(&pairs)
    }
}

impl<'a, K, V, H> BeamDecode<'a> for HashMap<K, V, H>
where
    K: BeamDecode<'a> + Eq + core::hash::Hash,
    V: BeamDecode<'a>,
    H: BuildHasher + Default,
{
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        ensure_is_map(dec.read, word)?;
        let raw_pairs = checked_map_pairs(dec.read, word.raw())?;
        let mut out = HashMap::with_capacity_and_hasher(raw_pairs.len(), H::default());
        for (kr, vr) in raw_pairs {
            let k = K::decode_beam(dec, BrandWord::from_raw_unchecked_brand(kr))?;
            let v = V::decode_beam(dec, BrandWord::from_raw_unchecked_brand(vr))?;
            if out.insert(k, v).is_some() {
                return Err(COLLIDING_KEYS);
            }
        }
        Ok(out)
    }
}

impl<K: BeamEncode, V: BeamEncode> BeamEncode for BTreeMap<K, V> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut pairs = Vec::with_capacity(self.len());
        for (k, v) in self {
            pairs.push((k.encode_beam(sink)?, v.encode_beam(sink)?));
        }
        sink.write_map_pairs(&pairs)
    }
}

impl<'a, K, V> BeamDecode<'a> for BTreeMap<K, V>
where
    K: BeamDecode<'a> + Ord,
    V: BeamDecode<'a>,
{
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, CoreDecodeError> {
        ensure_is_map(dec.read, word)?;
        let raw_pairs = checked_map_pairs(dec.read, word.raw())?;
        let mut out = BTreeMap::new();
        for (kr, vr) in raw_pairs {
            let k = K::decode_beam(dec, BrandWord::from_raw_unchecked_brand(kr))?;
            let v = V::decode_beam(dec, BrandWord::from_raw_unchecked_brand(vr))?;
            if out.insert(k, v).is_some() {
                return Err(COLLIDING_KEYS);
            }
        }
        Ok(out)
    }
}

macro_rules! bare_import_policy_body {
    () => {
        type Value = Self;
        type Error = core::convert::Infallible;

        fn decode_reply(
            reply: crate::imports::ImportReply,
        ) -> Result<Self, crate::imports::ImportError> {
            crate::imports::decode_import_reply(reply)
        }
    };
}

macro_rules! bare_import_policy {
    ($($ty:ty),+ $(,)?) => {
        $(impl crate::imports::ImportResultPolicy for $ty { bare_import_policy_body!(); })+
    };
}

bare_import_policy!(
    (),
    bool,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    f32,
    f64,
    String,
    Bytes,
    ByteList,
    BigInt,
    Atom,
    CorePid,
    ErlyPid,
    ErlyPort,
    ErlyRef,
    RawWord,
    OwnedTerm,
    erly_etf::Term,
);

impl<T> crate::imports::ImportResultPolicy for Box<T>
where
    T: for<'a> BeamDecode<'a>,
{
    bare_import_policy_body!();
}
impl<T> crate::imports::ImportResultPolicy for Option<T>
where
    T: for<'a> BeamDecode<'a>,
{
    bare_import_policy_body!();
}
impl<T> crate::imports::ImportResultPolicy for Vec<T>
where
    T: for<'a> BeamDecode<'a>,
{
    bare_import_policy_body!();
}
impl<T, const N: usize> crate::imports::ImportResultPolicy for [T; N]
where
    T: for<'a> BeamDecode<'a>,
{
    bare_import_policy_body!();
}
impl<K, V, H> crate::imports::ImportResultPolicy for HashMap<K, V, H>
where
    Self: for<'a> BeamDecode<'a>,
{
    bare_import_policy_body!();
}
impl<K, V> crate::imports::ImportResultPolicy for BTreeMap<K, V>
where
    Self: for<'a> BeamDecode<'a>,
{
    bare_import_policy_body!();
}
impl<T: ResourceState> crate::imports::ImportResultPolicy for CoreResource<T> {
    bare_import_policy_body!();
}
#[cfg(feature = "serde")]
impl<T: serde::de::DeserializeOwned> crate::imports::ImportResultPolicy for crate::types::Json<T> {
    bare_import_policy_body!();
}

macro_rules! impl_tuples {
    ($(($arity:literal : $($idx:tt => $name:ident),+)),+ $(,)?) => {
        $(
            impl<$($name: BeamEncode),+> BeamEncode for ($($name,)+) {
                #[inline]
                fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                    let elems = [$(self.$idx.encode_beam(sink)?),+];
                    sink.write_tuple(&elems)
                }
            }

            impl<$($name),+> crate::imports::ImportResultPolicy for ($($name,)+)
            where Self: for<'a> BeamDecode<'a> {
                bare_import_policy_body!();
            }

            impl<'a, $($name: BeamDecode<'a>),+> BeamDecode<'a> for ($($name,)+) {
                #[inline]
                fn decode_beam<'turn>(
                    dec: &TurnDecoder<'a, 'turn>,
                    word: BrandWord<'turn>,
                ) -> Result<Self, CoreDecodeError> {
                    if dec.read.tuple_arity(word) != Some($arity) {
                        return Err(CoreDecodeError::WrongType {
                            expected: "tuple of matching arity",
                            actual: describe_word_kind(dec.read, word),
                        });
                    }
                    Ok((
                        $(
                            {
                                let __elem = tuple_element(dec.read, word, $idx + 1)?;
                                $name::decode_beam(dec, __elem)
                                    .map_err(|__e| dec.record_index_err($idx, __elem, __e))?
                            },
                        )+
                    ))
                }
            }
        )+
    };
}

impl_tuples!(
    (1 : 0 => T0),
    (2 : 0 => T0, 1 => T1),
    (3 : 0 => T0, 1 => T1, 2 => T2),
    (4 : 0 => T0, 1 => T1, 2 => T2, 3 => T3),
    (5 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4),
    (6 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5),
    (7 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6),
    (8 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7),
    (9 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8),
    (10 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9),
    (11 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10),
    (12 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10, 11 => T11),
    (13 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10, 11 => T11, 12 => T12),
    (14 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10, 11 => T11, 12 => T12, 13 => T13),
    (15 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10, 11 => T11, 12 => T12, 13 => T13, 14 => T14),
    (16 : 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10, 11 => T11, 12 => T12, 13 => T13, 14 => T14, 15 => T15),
);

/// Number of argument roots that fit in the inline encoding buffer.
pub const INLINE_EVAL_ARITY: usize = 16;

/// The argument list for a BEAM call. Use a tuple of up to 16 arguments or a
/// slice, array, or vector of up to 255 encodable values.
///
/// `()` passes no arguments, `(value,)` passes one, `((x, y),)` passes one
/// BEAM tuple, and `(items,)` passes one BEAM list. Use `&[OwnedTerm]` for a
/// dynamic list of mixed argument types.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be used as BEAM call arguments",
    label = "expected a BEAM argument list",
    note = "use `()` for no args, `(value,)` for one arg, `((x, y),)` for one tuple, `(items,)` for one list, or `&[OwnedTerm]` for dynamic mixed args"
)]
pub trait EvalArgs {
    /// Number of arguments supplied by this value.
    fn arity(&self) -> usize;

    /// Encode all arguments in this cohort directly into `sink`, writing their
    /// root `RawWord`s into a caller-validated buffer of length `self.arity()`
    /// and returning the count.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if any argument fails validation or heap limits.
    fn encode_cohort<S: TermSink>(
        &self,
        sink: &mut S,
        out: &mut [RawWord],
    ) -> Result<usize, CoreEncodeError>;

    /// Encode all arguments in this cohort into an [`ImportArgBuilder`](crate::imports::ImportArgBuilder),
    /// keeping `<= 16` immediate arguments inline on the stack and spilling compound or
    /// `17..=255` arguments into a single `SPACE_DETACHED` multi-root slab.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if any argument fails validation or heap limits.
    fn encode_into_import_builder(
        &self,
        builder: &mut crate::imports::ImportArgBuilder<'_>,
    ) -> Result<(), CoreEncodeError>;
}

impl<C: EvalArgs + ?Sized> EvalArgs for &C {
    fn arity(&self) -> usize {
        (**self).arity()
    }

    #[inline]
    fn encode_cohort<S: TermSink>(
        &self,
        sink: &mut S,
        out: &mut [RawWord],
    ) -> Result<usize, CoreEncodeError> {
        (**self).encode_cohort(sink, out)
    }

    #[inline]
    fn encode_into_import_builder(
        &self,
        builder: &mut crate::imports::ImportArgBuilder<'_>,
    ) -> Result<(), CoreEncodeError> {
        (**self).encode_into_import_builder(builder)
    }
}

impl EvalArgs for () {
    fn arity(&self) -> usize {
        0
    }

    #[inline(always)]
    fn encode_cohort<S: TermSink>(
        &self,
        _sink: &mut S,
        _out: &mut [RawWord],
    ) -> Result<usize, CoreEncodeError> {
        Ok(0)
    }

    #[inline(always)]
    fn encode_into_import_builder(
        &self,
        _builder: &mut crate::imports::ImportArgBuilder<'_>,
    ) -> Result<(), CoreEncodeError> {
        Ok(())
    }
}

macro_rules! impl_eval_args_tuples {
    ($(($arity:literal : $($idx:tt => $name:ident),+)),+ $(,)?) => {
        $(
            impl<$($name: BeamEncode),+> EvalArgs for ($($name,)+) {
                fn arity(&self) -> usize {
                    $arity
                }

                #[inline]
                fn encode_cohort<S: TermSink>(
                    &self,
                    sink: &mut S,
                    out: &mut [RawWord],
                ) -> Result<usize, CoreEncodeError> {
                    let out = out.get_mut(..$arity).ok_or(CoreEncodeError::SystemLimit)?;
                    $(
                        out[$idx] = self.$idx.encode_beam(sink)?;
                    )+
                    Ok($arity)
                }

                #[inline]
                fn encode_into_import_builder(
                    &self,
                    builder: &mut crate::imports::ImportArgBuilder<'_>,
                ) -> Result<(), CoreEncodeError> {
                    $(
                        builder.push_encode(&self.$idx)?;
                    )+
                    Ok(())
                }
            }
        )+
    };
}

impl_eval_args_tuples!(
    (1 : 0 => A0),
    (2 : 0 => A0, 1 => A1),
    (3 : 0 => A0, 1 => A1, 2 => A2),
    (4 : 0 => A0, 1 => A1, 2 => A2, 3 => A3),
    (5 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4),
    (6 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5),
    (7 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6),
    (8 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7),
    (9 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8),
    (10 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9),
    (11 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9, 10 => A10),
    (12 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9, 10 => A10, 11 => A11),
    (13 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9, 10 => A10, 11 => A11, 12 => A12),
    (14 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9, 10 => A10, 11 => A11, 12 => A12, 13 => A13),
    (15 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9, 10 => A10, 11 => A11, 12 => A12, 13 => A13, 14 => A14),
    (16 : 0 => A0, 1 => A1, 2 => A2, 3 => A3, 4 => A4, 5 => A5, 6 => A6, 7 => A7, 8 => A8, 9 => A9, 10 => A10, 11 => A11, 12 => A12, 13 => A13, 14 => A14, 15 => A15),
);

impl<T: BeamEncode> EvalArgs for [T] {
    fn arity(&self) -> usize {
        self.len()
    }

    fn encode_cohort<S: TermSink>(
        &self,
        sink: &mut S,
        out: &mut [RawWord],
    ) -> Result<usize, CoreEncodeError> {
        let out = out
            .get_mut(..self.len())
            .ok_or(CoreEncodeError::SystemLimit)?;
        for (arg, root) in self.iter().zip(out.iter_mut()) {
            *root = arg.encode_beam(sink)?;
        }
        Ok(self.len())
    }

    fn encode_into_import_builder(
        &self,
        builder: &mut crate::imports::ImportArgBuilder<'_>,
    ) -> Result<(), CoreEncodeError> {
        for arg in self {
            builder.push_encode(arg)?;
        }
        Ok(())
    }
}

macro_rules! impl_eval_args_as_slice {
    ($container:ty, $($generics:tt)*) => {
        impl<T: BeamEncode, $($generics)*> EvalArgs for $container {
            fn arity(&self) -> usize {
                self.len()
            }

            fn encode_cohort<S: TermSink>(
                &self,
                sink: &mut S,
                out: &mut [RawWord],
            ) -> Result<usize, CoreEncodeError> {
                self.as_slice().encode_cohort(sink, out)
            }

            fn encode_into_import_builder(
                &self,
                builder: &mut crate::imports::ImportArgBuilder<'_>,
            ) -> Result<(), CoreEncodeError> {
                self.as_slice().encode_into_import_builder(builder)
            }
        }
    };
}

impl_eval_args_as_slice!(Vec<T>,);
impl_eval_args_as_slice!([T; N], const N: usize);

/// Encode arguments directly into `owner` and pass their relocated roots to
/// `finish` once encoding succeeds.
///
/// # Rollback boundary
///
/// If an argument fails to encode, `args` reports a different root count, or an encoder
/// panics, `owner` returns to its state before the call: the young cursor and
/// capacity, off-heap binaries, resource custody, and the pending-collection
/// flag. `finish` runs after encoding is committed.
///
/// That works because a synchronous encode never collects, sends, or traps.
/// The rollback does not reach anything outside `owner`:
///
/// - atoms and node names stay interned;
/// - a resource published into `resources` keeps its slot there while a Rust
///   handle to the resource lives;
/// - an encoder's own side effects, such as messages it sent, stay done;
/// - running out of memory in the global allocator aborts the OS process, so
///   there is nothing left to roll back. An isolate quota refusal is an
///   ordinary error and does roll back.
///
/// Encoding inside a native call has no rollback of its own. That covers
/// [`BifCtxSink`] and the `Env` that
/// [`with_nif_env`](dreamvm_core_bif::nif_rustler_bridge::with_nif_env) opens
/// for a Rustler NIF: its drop guard keeps the advanced heap cursors on return
/// and on unwind alike, and messages the call sent or a trap it handed over
/// stay committed.
///
/// # Errors
///
/// Returns [`CoreEncodeError`] if any argument fails validation or heap limits,
/// or [`CoreEncodeError::SystemLimit`] if arity exceeds 255 or the encoder
/// reports a different root count.
#[allow(clippy::too_many_arguments)]
pub fn with_encoded_eval_args<R>(
    args: &(impl EvalArgs + ?Sized),
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    nodes: Option<&NodeIdentityTable>,
    local_node: &str,
    creation: u32,
    finish: impl FnOnce(&mut RegionOwner, &[RawWord]) -> Result<R, CoreEncodeError>,
) -> Result<R, CoreEncodeError> {
    let arity = usize::from(u8::try_from(args.arity()).map_err(|_| CoreEncodeError::SystemLimit)?);
    let mut inline = [RawWord::NIL; INLINE_EVAL_ARITY];
    let mut spill = Vec::new();
    let roots = if let Some(roots) = inline.get_mut(..arity) {
        roots
    } else {
        spill
            .try_reserve_exact(arity)
            .map_err(|_| CoreEncodeError::SystemLimit)?;
        spill.resize(arity, RawWord::NIL);
        &mut spill
    };
    let from = owner.young_top;
    let mark = owner.young_mark();
    let mut rollback = DropGuard::new(owner, move |owner: &mut RegionOwner| {
        let rewound = owner.rewind_young(mark);
        debug_assert!(rewound, "a cohort encode never collects");
    });
    let (encoded, overflow) = rollback
        .with_heap_mut(|h| {
            let mut sink = HeapMutSink::new(h, atoms).with_local_node(local_node, creation);
            if let Some(res) = resources {
                sink = sink.with_shared_cold_table(res);
            }
            if let Some(n) = nodes {
                sink = sink.with_node_table(n);
            }
            args.encode_cohort(&mut sink, roots)
        })
        .ok_or(CoreEncodeError::SystemLimit)?;
    if encoded? != arity {
        return Err(CoreEncodeError::SystemLimit);
    }
    if let Some(ov) = overflow {
        rollback.absorb_overflow(ov, from, roots);
    }
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        return Err(CoreEncodeError::SystemLimit);
    }
    finish(DropGuard::dismiss(rollback), roots)
}

// ---------------------------------------------------------------------------
// Non-Generic `--emit=asm` Verification Probes (`0` `sret`, `0` `panic_bounds_check`)
// ---------------------------------------------------------------------------

/// Non-generic release codegen verification probe for [`FlatMapFieldCache`] +
/// integer field extraction (`Option<i64>` returns in `(rax, rdx)` with zero
/// `sret` spills and zero `panic_bounds_check` calls).
#[inline(never)]
#[must_use]
pub fn beam_decode_struct_ic_probe<'a, 'turn>(
    dec: &TurnDecoder<'a, 'turn>,
    map_word: BrandWord<'turn>,
    field_atom: u32,
    ic: &FlatMapFieldCache,
) -> Option<i64> {
    let field = ic.get_atom_field(dec.read, map_word, field_atom).ok()??;
    field.as_small()
}

/// Non-generic release codegen verification probe for direct 2-tuple encoding
/// into [`BifCtx`] (`8 B` `RawWord` in `rax`, zero `sret`, zero `panic_bounds_check`).
#[inline(never)]
#[must_use]
pub fn beam_encode_tuple_probe<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    a: i64,
    b: i64,
) -> u64 {
    let mut sink = BifCtxSink::new(ctx, atoms);
    match (a, b).encode_beam(&mut sink) {
        Ok(raw) => raw.0,
        Err(_) => 0,
    }
}

// ---------------------------------------------------------------------------
// On-Demand Diagnostic State Rendering (`#[derive(Inspect)]`)
// ---------------------------------------------------------------------------

/// Zero-ambient-cost diagnostic state rendering into any [`TermSink`]
/// (`SPACE_DETACHED` `HDR_FLATMAP` on demand for `dreamvm_native:get_state/1,2`,
/// interactive debugging, and crashdumps).
///
/// Derive with `#[derive(Inspect)]` and annotate secret fields or enum variants
/// with `#[inspect(redact)]` (emits `'$redacted'` for fields and unit variants,
/// or `{tag, '$redacted'}` for payload variants without reading their fields),
/// or transient fields with `#[inspect(skip)]`.
pub trait Inspect {
    /// Render a diagnostic BEAM term representation of `self` into `sink`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreEncodeError`] if atom or heap limits are exceeded, or
    /// [`CoreEncodeError::MapDuplicateKey`] if a map's keys render to equal terms (distinct Rust
    /// keys may share one rendering, so such a key type needs an unambiguous `Inspect`).
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError>;
}

/// Object-safe companion to [`Inspect`] for dynamic state-inspection hooks on
/// `TypedGenServer` and polyglot process homes.
pub trait DynInspect {
    /// Render `self` into a self-contained `SPACE_DETACHED` [`DetachedTermSlab`].
    ///
    /// # Errors
    ///
    /// As [`Inspect::render_inspect`]: atom or heap limits, or map keys that render equal.
    fn render_inspect_slab(
        &self,
        atoms: Arc<AtomTable>,
        resources: Option<Arc<SharedColdResourceTable>>,
    ) -> Result<DetachedTermSlab, CoreEncodeError>;
}

impl<T: Inspect + ?Sized> DynInspect for T {
    #[inline]
    fn render_inspect_slab(
        &self,
        atoms: Arc<AtomTable>,
        resources: Option<Arc<SharedColdResourceTable>>,
    ) -> Result<DetachedTermSlab, CoreEncodeError> {
        render_inspect_to_detached_slab(self, atoms, resources)
    }
}

/// Render an [`Inspect`] value directly into a self-contained `SPACE_DETACHED`
/// [`DetachedTermSlab`].
///
/// Identities render under the VM's own node context (the node table attached to `atoms`).
///
/// # Errors
///
/// Returns [`CoreEncodeError`] if rendering fails, as [`Inspect::render_inspect`] describes.
pub fn render_inspect_to_detached_slab<T: Inspect + ?Sized>(
    val: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
) -> Result<DetachedTermSlab, CoreEncodeError> {
    struct InspectAdapter<'a, T: ?Sized>(&'a T);
    impl<T: Inspect + ?Sized> BeamEncode for InspectAdapter<'_, T> {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            self.0.render_inspect(sink)
        }
    }
    encode_to_detached_slab(&InspectAdapter(val), atoms, resources)
}

impl<T: Inspect + ?Sized> Inspect for &T {
    #[inline]
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (**self).render_inspect(sink)
    }
}

impl<T: Inspect + ?Sized> Inspect for Box<T> {
    #[inline]
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (**self).render_inspect(sink)
    }
}

impl<T: Inspect + ?Sized> Inspect for Arc<T> {
    #[inline]
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (**self).render_inspect(sink)
    }
}

impl<T: Inspect + ?Sized> Inspect for std::rc::Rc<T> {
    #[inline]
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        (**self).render_inspect(sink)
    }
}

macro_rules! impl_inspect_via_encode {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Inspect for $ty {
                #[inline]
                fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                    BeamEncode::encode_beam(self, sink)
                }
            }
        )*
    };
}

impl_inspect_via_encode!(
    (),
    bool,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    f32,
    f64,
    str,
    String,
    Bytes,
    ByteList,
    BigInt,
    Atom,
    ErlyPid,
    ErlyPort,
    ErlyRef,
    CorePid,
    RawWord,
    OwnedTerm,
    erly_etf::Term,
);

impl<T: Inspect> Inspect for Option<T> {
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Some(v) => v.render_inspect(sink),
            None => sink.write_immediate(RawWord::atom(ATOM_UNDEFINED)),
        }
    }
}

impl<T: Inspect, E: Inspect> Inspect for Result<T, E> {
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Ok(v) => {
                let ok = sink.write_immediate(RawWord::atom(ATOM_OK))?;
                let vw = v.render_inspect(sink)?;
                sink.write_tuple(&[ok, vw])
            }
            Err(e) => {
                let err = sink.write_immediate(RawWord::atom(ATOM_ERROR))?;
                let ew = e.render_inspect(sink)?;
                sink.write_tuple(&[err, ew])
            }
        }
    }
}

impl<T: Inspect> Inspect for [T] {
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut rendered = Vec::with_capacity(self.len());
        for item in self {
            rendered.push(item.render_inspect(sink)?);
        }
        let mut list = sink.write_immediate(RawWord::nil())?;
        for w in rendered.into_iter().rev() {
            list = sink.write_cons(w, list)?;
        }
        Ok(list)
    }
}

impl<T: Inspect> Inspect for Vec<T> {
    #[inline]
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        self.as_slice().render_inspect(sink)
    }
}

impl<T: Inspect, const N: usize> Inspect for [T; N] {
    #[inline]
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        self.as_slice().render_inspect(sink)
    }
}

impl<K: Inspect, V: Inspect> Inspect for BTreeMap<K, V> {
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut pairs = Vec::with_capacity(self.len());
        for (k, v) in self {
            pairs.push((k.render_inspect(sink)?, v.render_inspect(sink)?));
        }
        sink.write_map_pairs(&pairs)
    }
}

impl<K: Inspect, V: Inspect, H: BuildHasher> Inspect for HashMap<K, V, H> {
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        let mut pairs = Vec::with_capacity(self.len());
        for (k, v) in self {
            pairs.push((k.render_inspect(sink)?, v.render_inspect(sink)?));
        }
        sink.write_map_pairs(&pairs)
    }
}

impl<T: dreamvm_resources::NifResource> Inspect for CoreResource<T> {
    fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        static K_RES: CachedAtomKey = CachedAtomKey::new("__resource__");
        static K_CLOSED: CachedAtomKey = CachedAtomKey::new("closed");
        let k_res = sink.intern_cached_atom(&K_RES)?;
        let v_res = sink.intern_atom_str(T::RESOURCE_NAME)?;
        let k_closed = sink.intern_cached_atom(&K_CLOSED)?;
        let v_closed = sink.write_immediate(RawWord::atom(if self.is_closed() {
            ATOM_TRUE
        } else {
            ATOM_FALSE
        }))?;
        sink.write_map_pairs(&[(k_closed, v_closed), (k_res, v_res)])
    }
}

macro_rules! impl_inspect_tuples {
    ($(($($idx:tt => $T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: Inspect),+> Inspect for ($($T,)+) {
                fn render_inspect<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                    let elems = [$(self.$idx.render_inspect(sink)?),+];
                    sink.write_tuple(&elems)
                }
            }
        )+
    };
}

impl_inspect_tuples!(
    (0 => T0),
    (0 => T0, 1 => T1),
    (0 => T0, 1 => T1, 2 => T2),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4),
    (0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5),
);

#[cfg(test)]
mod decode_failure_tests {
    use super::{CoreDecodeError, DecodeFailure, OwnedTerm};

    #[test]
    fn wrong_type_keeps_the_charlist_hint_and_field_path() {
        let failure = DecodeFailure {
            raw_term: OwnedTerm::nil(),
            path: ".name".to_owned(),
            observed: "list [104, 105]".to_owned(),
            error: CoreDecodeError::WrongType {
                expected: "UTF-8 binary",
                actual: "list",
            },
        };
        let message = failure.to_string();
        assert!(message.starts_with("expected UTF-8 binary at .name, got list [104, 105]"));
        assert!(message.contains("charlist"));
        assert!(message.contains("Vec<u32>"));
    }
}
