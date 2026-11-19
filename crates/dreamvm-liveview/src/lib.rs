//! Typed Rust callbacks for Phoenix LiveView's original calling process.
//!
//! The socket owns persistent assigns. Each callback borrows its arguments,
//! decodes the declared fields, and returns updates to Phoenix's ordinary
//! assign machinery. Callbacks are synchronous and must remain bounded.
//! [`heex!`] compiles flat HTML with escaped `{@field}` text dynamics.
//!
//! Compile an escaped text template against a Rust struct:
//! ```
//! use dreamvm_liveview::{Assigns, heex};
//! #[derive(Assigns)]
//! struct Counter { count: i64 }
//! let template = heex!(Counter, "<p>{@count}</p>");
//! assert_eq!((template.slots[0].render)(&Counter { count: 42 }), "42");
//! ```
//!
//! Unknown template fields fail at Rust compile time:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { count: i64 }
//! let _ = heex!(Assigns, "<p>{@missing}</p>");
//! ```
//!
//! Attribute slots are outside the supported escaped text subset:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { label: String }
//! let _ = heex!(Assigns, "<div class={@label}>value</div>");
//! ```
//!
//! Raw-text elements use a different language and also reject dynamic slots:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { label: String }
//! let _ = heex!(Assigns, "<script>{@label}</script>");
//! ```

#![forbid(unsafe_code)]

mod dispatch;

dreamvm_native::bif::bif_module!("dreamvm_liveview");
pub mod html;

use dreamvm_native::__private::core_bif::CoreBifEnv;
use dreamvm_native::__private::core_heap::binary::{
    BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, read_binary,
};
use dreamvm_native::__private::core_heap::flatmap::{MAX_FLATMAP_ARITY, find_atom_key_fast};
use dreamvm_native::__private::core_heap::hamt::{alloc_empty_hamt_raw, hamt_get, hamt_insert_raw};
use dreamvm_native::__private::core_heap::region::{
    OffHeapBinTable, TurnRead, compute_key_tuple_flags,
};
use dreamvm_native::__private::core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, BrandWord, HDR_BIG_INT, HDR_FLATMAP, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
};
use dreamvm_native::__private::nif::core_codec::{
    BeamDecode as CoreBeamDecode, BeamEncode as CoreBeamEncode, BifCtxSink, FlatMapFieldCache,
    TurnByteScratch, TurnDecoder,
};
use dreamvm_native::bif::{BifArgs, MapValueRef};
use dreamvm_native::prelude::{Pid, atom};

pub use dispatch::{core_liveview_handle_event_probe, lookup_core_liveview_bif};
pub use dreamvm_liveview_macro::{Assigns, LiveEvent, heex};
#[doc(hidden)]
pub use inventory;

/// Compiled flat HTML, with one more static segment than dynamic slots.
pub struct Template<A: 'static> {
    /// Literal HTML segments surrounding dynamic text.
    pub statics: &'static [&'static str],
    /// Stable identity for the static tree.
    pub fingerprint: u64,
    /// Typed escaped text slots and their assign dependencies.
    pub slots: &'static [Slot<A>],
}
/// One escaped text slot. Construct with [`heex!`].
pub struct Slot<A> {
    /// Assign name controlling whether the slot changed.
    pub field: &'static str,
    /// Render escaped text from typed assigns.
    pub render: fn(&A) -> String,
}

/// Scalar values supported by the first LiveView assigns and push protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Signed integer covering the full Rust `i64` range.
    Integer(i64),
    /// UTF-8 binary.
    Text(String),
    /// Canonical boolean atom.
    Bool(bool),
}
impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}
impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}
impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

/// Callback or field conversion failure. The adapter receives `error:badarg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewError {
    /// View name does not identify a registered view.
    UnknownView,
    /// Event name is outside the declared enum.
    UnknownEvent,
    /// The original term owner refuses a bounded field projection.
    ProjectionRefused,
    /// Required field is absent or has an incompatible scalar type.
    InvalidField,
}
impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ViewError {}

/// Decode one scalar while its original term remains borrowed.
pub trait Field: Sized {
    /// Read a declared field without retaining its process term.
    ///
    /// # Errors
    /// Returns `InvalidField` for an incompatible scalar value.
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError>;

    /// Read a declared field directly from a Next-Gen `TurnRead` without closure hops.
    #[doc(hidden)]
    fn read_core<'a, 'turn>(
        _read: &'a TurnRead<'a, 'turn>,
        _word: BrandWord<'turn>,
        _atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        Err(ViewError::InvalidField)
    }

    /// Read a declared field directly from `TurnRead` with `TAG_OVERFLOW` spill support.
    #[doc(hidden)]
    fn read_core_ov<'a, 'turn>(
        read: &'a TurnRead<'a, 'turn>,
        _overflow: &'a [RawWord],
        word: BrandWord<'turn>,
        atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        Self::read_core(read, word, atoms)
    }

    /// Encode a scalar assign field directly onto `CoreBifEnv` (`BifCtx`).
    #[doc(hidden)]
    fn encode_core<'call>(
        &self,
        _env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<RawWord, ViewError> {
        Err(ViewError::ProjectionRefused)
    }
}

impl Field for i64 {
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError> {
        value
            .as_i64()
            .map_err(|_| ViewError::ProjectionRefused)?
            .ok_or(ViewError::InvalidField)
    }

    fn read_core<'a, 'turn>(
        read: &'a TurnRead<'a, 'turn>,
        word: BrandWord<'turn>,
        atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        if let Some(small) = word.as_small() {
            return Ok(small);
        }
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(read, atoms, &scratch);
        i64::decode_beam(&dec, word).map_err(|_| ViewError::InvalidField)
    }

    fn read_core_ov<'a, 'turn>(
        read: &'a TurnRead<'a, 'turn>,
        overflow: &'a [RawWord],
        word: BrandWord<'turn>,
        atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        if let Some(small) = word.as_small() {
            return Ok(small);
        }
        let raw = word.raw();
        if (raw.0 & TAG_MASK) == TAG_BOXED {
            return Self::read_core(read, word, atoms);
        }
        read_overflow_i64(overflow, raw).ok_or(ViewError::InvalidField)
    }

    fn encode_core<'call>(
        &self,
        env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<RawWord, ViewError> {
        let mut sink = BifCtxSink::new(env.ctx, env.atoms);
        self.encode_beam(&mut sink)
            .map_err(|_| ViewError::ProjectionRefused)
    }
}

impl Field for String {
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError> {
        value
            .with_binary_bytes(|bytes| {
                std::str::from_utf8(bytes)
                    .map(str::to_owned)
                    .map_err(|_| ViewError::InvalidField)
            })
            .map_err(|_| ViewError::ProjectionRefused)?
            .ok_or(ViewError::InvalidField)?
    }

    fn read_core<'a, 'turn>(
        read: &'a TurnRead<'a, 'turn>,
        word: BrandWord<'turn>,
        _atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        let view = read_binary(read, word).ok_or(ViewError::InvalidField)?;
        std::str::from_utf8(view.as_slice())
            .map(str::to_owned)
            .map_err(|_| ViewError::InvalidField)
    }

    fn read_core_ov<'a, 'turn>(
        read: &'a TurnRead<'a, 'turn>,
        overflow: &'a [RawWord],
        word: BrandWord<'turn>,
        _atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        let view = read_binary_ov(read, overflow, word.raw()).ok_or(ViewError::InvalidField)?;
        std::str::from_utf8(view.as_slice())
            .map(str::to_owned)
            .map_err(|_| ViewError::InvalidField)
    }

    fn encode_core<'call>(
        &self,
        env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<RawWord, ViewError> {
        Ok(alloc_binary_raw(&mut env.ctx.heap, self.as_bytes()))
    }
}

impl Field for bool {
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError> {
        match value
            .as_atom()
            .map_err(|_| ViewError::ProjectionRefused)?
            .as_ref()
            .map(|atom| atom.as_str())
        {
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            _ => Err(ViewError::InvalidField),
        }
    }

    fn read_core<'a, 'turn>(
        _read: &'a TurnRead<'a, 'turn>,
        word: BrandWord<'turn>,
        _atoms: &'a AtomTable,
    ) -> Result<Self, ViewError> {
        match word.as_atom() {
            Some(ATOM_TRUE) => Ok(true),
            Some(ATOM_FALSE) => Ok(false),
            _ => Err(ViewError::InvalidField),
        }
    }

    fn encode_core<'call>(
        &self,
        _env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<RawWord, ViewError> {
        Ok(RawWord::atom(if *self { ATOM_TRUE } else { ATOM_FALSE }))
    }
}

/// Maximum candidate pairs examined by one synchronous field lookup.
/// Immutable maps use their existing hash route, so this is a work bound,
/// not a limit on total assigns or payload map size.
pub const MAX_MAP_PAIRS: usize = 4096;

#[inline]
fn lookup_atom_existing(atoms: &AtomTable, name: &str) -> Option<u32> {
    atoms.with_read_slice(|slice| {
        slice
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, s)| (s == name).then_some(idx as u32))
    })
}

#[inline(always)]
pub(crate) fn object_tail_ov<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    overflow: &'a [RawWord],
    raw: RawWord,
    expected_ptr_tag: u64,
) -> Option<&'a [RawWord]> {
    let tag = raw.0 & TAG_MASK;
    if tag == expected_ptr_tag {
        read.space_slice(raw.0).get((raw.0 >> 5) as usize..)
    } else if let Some((orig_tag, idx)) = raw.as_overflow_ref() {
        core::hint::cold_path();
        if orig_tag == expected_ptr_tag {
            overflow.get(idx..)
        } else {
            None
        }
    } else {
        None
    }
}

#[cold]
#[inline(never)]
fn read_overflow_i64(overflow: &[RawWord], raw: RawWord) -> Option<i64> {
    let (orig_tag, idx) = raw.as_overflow_ref()?;
    if orig_tag != TAG_BOXED {
        return None;
    }
    let tail = overflow.get(idx..)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
        return None;
    }
    let neg = RawWord::big_int_is_negative(hdr);
    let n = RawWord::header_payload(hdr);
    if n == 0 {
        return Some(0);
    }
    if n > 1 {
        return None;
    }
    let limb = tail.get(1)?.0;
    if !neg {
        i64::try_from(limb).ok()
    } else if limb == (1u64 << 63) {
        Some(i64::MIN)
    } else {
        i64::try_from(limb).ok().map(|v| -v)
    }
}

#[inline(always)]
pub(crate) fn read_binary_ov<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    overflow: &'a [RawWord],
    raw: RawWord,
) -> Option<BinView<'a>> {
    if (raw.0 & TAG_MASK) == TAG_BOXED {
        return read_binary(read, BrandWord::from_raw_unchecked_brand(raw));
    }
    read_binary_ov_slow(read, overflow, raw)
}

#[cold]
#[inline(never)]
fn read_binary_ov_slow<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    overflow: &'a [RawWord],
    raw: RawWord,
) -> Option<BinView<'a>> {
    let tail = object_tail_ov(read, overflow, raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let (orig_tail, byte_off, byte_len) = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => (tail, 0usize, RawWord::header_payload(hdr)),
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 || bit_off_rem != 0 {
                return None;
            }
            let orig = *sub.get(1)?;
            let off = sub.get(2)?.0 as usize;
            let len = sub.get(3)?.0 as usize;
            (object_tail_ov(read, overflow, orig, TAG_BOXED)?, off, len)
        }
        _ => return None,
    };
    let orig_hdr = orig_tail.first()?.0;
    let end = byte_off.checked_add(byte_len)?;
    match orig_hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let total = RawWord::header_payload(orig_hdr);
            if end > total {
                return None;
            }
            let data_words = total.div_ceil(8);
            let words = orig_tail.get(1..1 + data_words)?;
            if total <= ON_HEAP_BIN_LIMIT {
                let mut full = [0u8; ON_HEAP_BIN_LIMIT];
                for (dst_chunk, w) in full.as_chunks_mut::<8>().0.iter_mut().zip(words.iter()) {
                    *dst_chunk = w.0.to_le_bytes();
                }
                let window = full.get(byte_off..end)?;
                let mut out = [0u8; ON_HEAP_BIN_LIMIT];
                for (d, &s) in out.iter_mut().zip(window.iter()) {
                    *d = s;
                }
                Some(BinView::Inline {
                    buf: out,
                    len: byte_len as u8,
                })
            } else {
                let mut full = Vec::with_capacity(data_words.saturating_mul(8));
                for w in words {
                    full.extend_from_slice(&w.0.to_le_bytes());
                }
                full.truncate(total);
                Some(BinView::Owned(full.get(byte_off..end)?.to_vec()))
            }
        }
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(orig_hdr);
            if end > total {
                return None;
            }
            let bin_id = orig_tail.get(1)?.0 as u32;
            let full = read.bins().get_slice(bin_id, total)?;
            Some(BinView::Borrowed(full.get(byte_off..end)?))
        }
        _ => None,
    }
}

#[cold]
#[inline(never)]
fn lookup_atom_in_overflow_map<'a>(
    read: &TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    map: RawWord,
    sub: u64,
    atom_id: u32,
) -> Result<Option<RawWord>, ViewError> {
    let target = RawWord::atom(atom_id);
    if sub == HDR_FLATMAP {
        let tail = object_tail_ov(read, overflow, map, TAG_BOXED).ok_or(ViewError::InvalidField)?;
        let hdr = tail.first().ok_or(ViewError::InvalidField)?.0;
        let arity = RawWord::header_payload(hdr);
        if arity == 0 {
            return Ok(None);
        }
        if arity > MAX_FLATMAP_ARITY {
            return Err(ViewError::InvalidField);
        }
        let kt = *tail.get(1).ok_or(ViewError::InvalidField)?;
        let ks_tail =
            object_tail_ov(read, overflow, kt, TAG_BOXED).ok_or(ViewError::InvalidField)?;
        let kt_hdr = ks_tail.first().ok_or(ViewError::InvalidField)?.0;
        if (kt_hdr & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE || RawWord::header_payload(kt_hdr) != arity {
            return Err(ViewError::InvalidField);
        }
        let keys = ks_tail.get(1..1 + arity).ok_or(ViewError::InvalidField)?;
        let vals = tail.get(2..2 + arity).ok_or(ViewError::InvalidField)?;
        let Some(val_idx) = find_atom_key_fast(keys, target) else {
            return Ok(None);
        };
        Ok(vals.get(val_idx).copied())
    } else {
        hamt_lookup_atom_ov(read, overflow, map, target)
    }
}

#[cold]
#[inline(never)]
fn hamt_lookup_atom_ov<'a>(
    read: &TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    mut node: RawWord,
    target_key: RawWord,
) -> Result<Option<RawWord>, ViewError> {
    let hash = target_key.phash2_mix32();
    let mut shift = 0u32;
    let mut examined = 0usize;
    loop {
        let Some(tail) = object_tail_ov(read, overflow, node, TAG_BOXED) else {
            return Err(ViewError::InvalidField);
        };
        let Some(&hdr_w) = tail.first() else {
            return Err(ViewError::InvalidField);
        };
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return Err(ViewError::InvalidField);
        }
        if RawWord::is_hamt_collision(hdr) {
            let len = RawWord::hamt_child_len(hdr);
            let Some(pairs) = tail.get(1..1 + len) else {
                return Err(ViewError::InvalidField);
            };
            for &leaf in pairs {
                examined += 1;
                if examined > MAX_MAP_PAIRS {
                    return Err(ViewError::ProjectionRefused);
                }
                let Some([k_w, v_w]) = object_tail_ov(read, overflow, leaf, TAG_CONS)
                    .and_then(|s| s.first_chunk::<2>())
                else {
                    continue;
                };
                if *k_w == target_key {
                    return Ok(Some(*v_w));
                }
            }
            return Ok(None);
        }
        let bit = 1u32 << (hash.unbounded_shr(shift) & 0x1F);
        let bitmap = RawWord::hamt_bitmap(hdr);
        if (bitmap & bit) == 0 {
            return Ok(None);
        }
        let slot = (bitmap & (bit - 1)).count_ones() as usize;
        let Some(&entry) = tail.get(1 + slot) else {
            return Err(ViewError::InvalidField);
        };
        if let Some([k_w, v_w]) =
            object_tail_ov(read, overflow, entry, TAG_CONS).and_then(|s| s.first_chunk::<2>())
        {
            examined += 1;
            if examined > MAX_MAP_PAIRS {
                return Err(ViewError::ProjectionRefused);
            }
            return Ok((*k_w == target_key).then_some(*v_w));
        }
        node = entry;
        shift += 5;
        if shift > 35 {
            return Ok(None);
        }
    }
}

/// Direct zero-closure borrowed map reader over `TurnRead` (`HDR_FLATMAP` + `HDR_HAMT_NODE` + `TAG_OVERFLOW`).
#[derive(Clone, Copy)]
pub struct CorePayload<'a> {
    spaces: [&'a [RawWord]; 4],
    overflow: &'a [RawWord],
    bins: &'a OffHeapBinTable,
    atoms: &'a AtomTable,
    root: RawWord,
}

impl<'a> CorePayload<'a> {
    /// Constructs a [`CorePayload`] borrowing `spaces`, `bins`, and `atoms` directly.
    #[inline(always)]
    #[must_use]
    pub const fn new(
        spaces: [&'a [RawWord]; 4],
        bins: &'a OffHeapBinTable,
        atoms: &'a AtomTable,
        root: RawWord,
    ) -> Self {
        Self {
            spaces,
            overflow: &[],
            bins,
            atoms,
            root,
        }
    }

    /// Constructs a [`CorePayload`] including the active `OverflowScratch` slice for
    /// seamless `TAG_OVERFLOW`-spilled input decoding.
    #[inline(always)]
    #[must_use]
    pub const fn with_overflow(
        spaces: [&'a [RawWord]; 4],
        overflow: &'a [RawWord],
        bins: &'a OffHeapBinTable,
        atoms: &'a AtomTable,
        root: RawWord,
    ) -> Self {
        Self {
            spaces,
            overflow,
            bins,
            atoms,
            root,
        }
    }

    #[inline(always)]
    fn turn_read(&self) -> TurnRead<'a, 'a> {
        TurnRead::new(self.spaces, self.bins)
    }

    fn map_header_tail(
        &self,
        read: &TurnRead<'a, 'a>,
        word: RawWord,
    ) -> Option<(u64, &'a [RawWord])> {
        let tail = object_tail_ov(read, self.overflow, word, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        let sub = hdr & HDR_SUBTAG_MASK;
        if sub == HDR_FLATMAP || sub == HDR_HAMT_NODE {
            Some((sub, tail))
        } else {
            None
        }
    }

    /// Decodes an atom-keyed assign using a 1-slot `FlatMapFieldCache` (`HDR_KEY_TUPLE` IC),
    /// falling back to `O(1)` `hamt_get` when the socket map exceeds 32 keys (and supporting
    /// `TAG_OVERFLOW`-spilled maps transparently).
    ///
    /// # Errors
    ///
    /// Returns [`ViewError::InvalidField`] if the root is not a map, `key` is missing,
    /// or the field value does not match `T`, or [`ViewError::ProjectionRefused`] if
    /// bounded map traversal is exceeded.
    pub fn assign_cached<T: Field>(
        self,
        key: &'static str,
        cache: &FlatMapFieldCache,
    ) -> Result<T, ViewError> {
        let read = self.turn_read();
        let Some((sub, _)) = self.map_header_tail(&read, self.root) else {
            return Err(ViewError::InvalidField);
        };
        let atom_id = lookup_atom_existing(self.atoms, key).ok_or(ViewError::InvalidField)?;
        let val_bw = if (self.root.0 & TAG_MASK) == TAG_BOXED {
            let map_bw = BrandWord::from_raw_unchecked_brand(self.root);
            if sub == HDR_FLATMAP {
                cache
                    .get_atom_field(&read, map_bw, atom_id)
                    .map_err(|_| ViewError::InvalidField)?
                    .ok_or(ViewError::InvalidField)?
            } else {
                hamt_get(
                    &read,
                    map_bw,
                    BrandWord::from_raw_unchecked_brand(RawWord::atom(atom_id)),
                )
                .ok_or(ViewError::InvalidField)?
            }
        } else {
            let val_raw =
                lookup_atom_in_overflow_map(&read, self.overflow, self.root, sub, atom_id)?
                    .ok_or(ViewError::InvalidField)?;
            BrandWord::from_raw_unchecked_brand(val_raw)
        };
        T::read_core_ov(&read, self.overflow, val_bw, self.atoms)
    }

    /// Decodes a string-keyed client event, `params`, or `session` field without allocating.
    ///
    /// # Errors
    ///
    /// Returns [`ViewError::InvalidField`] if the root is not a map, `key` is missing,
    /// or the field value does not match `T`, or [`ViewError::ProjectionRefused`] if
    /// `MAX_MAP_PAIRS` is exceeded.
    pub fn get<T: Field>(self, key: &str) -> Result<T, ViewError> {
        let read = self.turn_read();
        let Some((sub, tail)) = self.map_header_tail(&read, self.root) else {
            return Err(ViewError::InvalidField);
        };
        let needle = key.as_bytes();
        let val_raw = if sub == HDR_FLATMAP {
            let hdr = tail.first().ok_or(ViewError::InvalidField)?.0;
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_MAP_PAIRS {
                return Err(ViewError::ProjectionRefused);
            }
            if arity == 0 {
                return Err(ViewError::InvalidField);
            }
            let kt = *tail.get(1).ok_or(ViewError::InvalidField)?;
            let ks = object_tail_ov(&read, self.overflow, kt, TAG_BOXED)
                .ok_or(ViewError::InvalidField)?;
            if (ks.first().ok_or(ViewError::InvalidField)?.0 & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE {
                return Err(ViewError::InvalidField);
            }
            let keys = ks.get(1..1 + arity).ok_or(ViewError::InvalidField)?;
            let vals = tail.get(2..2 + arity).ok_or(ViewError::InvalidField)?;
            let mut found = None;
            for (&k_raw, &v_raw) in keys.iter().zip(vals.iter()) {
                if let Some(bin) = read_binary_ov(&read, self.overflow, k_raw)
                    && bin.as_slice() == needle
                {
                    found = Some(v_raw);
                    break;
                }
            }
            found.ok_or(ViewError::InvalidField)?
        } else {
            hamt_lookup_binary_bounded(&read, self.overflow, self.root, needle)?
                .ok_or(ViewError::InvalidField)?
        };
        T::read_core_ov(
            &read,
            self.overflow,
            BrandWord::from_raw_unchecked_brand(val_raw),
            self.atoms,
        )
    }

    pub(crate) fn changed(self, key: &'static str) -> Result<bool, ViewError> {
        let read = self.turn_read();
        let Some((sub, _)) = self.map_header_tail(&read, self.root) else {
            return Err(ViewError::InvalidField);
        };
        let Some(changed_atom) = lookup_atom_existing(self.atoms, "__changed__") else {
            return Ok(true);
        };
        let changes_opt = if (self.root.0 & TAG_MASK) == TAG_BOXED {
            let map_bw = BrandWord::from_raw_unchecked_brand(self.root);
            if sub == HDR_FLATMAP {
                let cache = FlatMapFieldCache::new();
                cache
                    .get_atom_field(&read, map_bw, changed_atom)
                    .map_err(|_| ViewError::InvalidField)?
                    .map(BrandWord::raw)
            } else {
                hamt_get(
                    &read,
                    map_bw,
                    BrandWord::from_raw_unchecked_brand(RawWord::atom(changed_atom)),
                )
                .map(BrandWord::raw)
            }
        } else {
            lookup_atom_in_overflow_map(&read, self.overflow, self.root, sub, changed_atom)?
        };
        let Some(changes_raw) = changes_opt else {
            return Ok(true);
        };
        if let Some(a_id) = changes_raw.as_atom()
            && lookup_atom_existing(self.atoms, "nil") == Some(a_id)
        {
            return Ok(true);
        }
        let Some((c_sub, _)) = self.map_header_tail(&read, changes_raw) else {
            return Err(ViewError::InvalidField);
        };
        let Some(field_atom) = lookup_atom_existing(self.atoms, key) else {
            return Ok(false);
        };
        let present = if (changes_raw.0 & TAG_MASK) == TAG_BOXED {
            let changes_bw = BrandWord::from_raw_unchecked_brand(changes_raw);
            if c_sub == HDR_FLATMAP {
                let cache = FlatMapFieldCache::new();
                cache
                    .get_atom_field(&read, changes_bw, field_atom)
                    .map_err(|_| ViewError::InvalidField)?
                    .is_some()
            } else {
                hamt_get(
                    &read,
                    changes_bw,
                    BrandWord::from_raw_unchecked_brand(RawWord::atom(field_atom)),
                )
                .is_some()
            }
        } else {
            lookup_atom_in_overflow_map(&read, self.overflow, changes_raw, c_sub, field_atom)?
                .is_some()
        };
        Ok(present)
    }
}

fn binary_hamt_hash32(bytes: &[u8]) -> u32 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    let mut mix_u64 = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0100_0000_01B3);
    };
    mix_u64((bytes.len() as u64) * 8);
    let (chunks, rem) = bytes.as_chunks::<8>();
    for chunk in chunks {
        mix_u64(u64::from_le_bytes(*chunk));
    }
    for &b in rem {
        mix_u64(u64::from(b));
    }
    ((h ^ (h >> 32)) as u32) | 1
}

fn hamt_lookup_binary_bounded<'a>(
    read: &'a TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    mut node: RawWord,
    needle: &[u8],
) -> Result<Option<RawWord>, ViewError> {
    let hash = binary_hamt_hash32(needle);
    let mut shift = 0u32;
    let mut examined = 0usize;
    loop {
        let Some(tail) = object_tail_ov(read, overflow, node, TAG_BOXED) else {
            return Err(ViewError::InvalidField);
        };
        let Some(&hdr_w) = tail.first() else {
            return Err(ViewError::InvalidField);
        };
        let hdr = hdr_w.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
            return Err(ViewError::InvalidField);
        }
        if RawWord::is_hamt_collision(hdr) {
            let len = RawWord::hamt_child_len(hdr);
            let Some(pairs) = tail.get(1..1 + len) else {
                return Err(ViewError::InvalidField);
            };
            for &leaf in pairs {
                examined += 1;
                if examined > MAX_MAP_PAIRS {
                    return Err(ViewError::ProjectionRefused);
                }
                let Some([k_w, v_w]) = object_tail_ov(read, overflow, leaf, TAG_CONS)
                    .and_then(|s| s.first_chunk::<2>())
                else {
                    continue;
                };
                if let Some(bin) = read_binary_ov(read, overflow, *k_w)
                    && bin.as_slice() == needle
                {
                    return Ok(Some(*v_w));
                }
            }
            return Ok(None);
        }
        let bit = 1u32 << (hash.unbounded_shr(shift) & 0x1F);
        let bitmap = RawWord::hamt_bitmap(hdr);
        if (bitmap & bit) == 0 {
            return Ok(None);
        }
        let slot = (bitmap & (bit - 1)).count_ones() as usize;
        let Some(&entry) = tail.get(1 + slot) else {
            return Err(ViewError::InvalidField);
        };
        if let Some([k_w, v_w]) =
            object_tail_ov(read, overflow, entry, TAG_CONS).and_then(|s| s.first_chunk::<2>())
        {
            examined += 1;
            if examined > MAX_MAP_PAIRS {
                return Err(ViewError::ProjectionRefused);
            }
            return if let Some(bin) = read_binary_ov(read, overflow, *k_w)
                && bin.as_slice() == needle
            {
                Ok(Some(*v_w))
            } else {
                Ok(None)
            };
        }
        node = entry;
        shift += 5;
        if shift > 35 {
            return Ok(None);
        }
    }
}

#[derive(Clone, Copy)]
enum PayloadInner<'call> {
    Legacy { args: BifArgs<'call>, index: usize },
    Core(CorePayload<'call>),
}

/// Borrowed argument map. Only declared fields are projected and decoded.
#[derive(Clone, Copy)]
pub struct Payload<'call> {
    inner: PayloadInner<'call>,
}
impl<'call> Payload<'call> {
    pub(crate) fn new(args: BifArgs<'call>, index: usize) -> Self {
        Self {
            inner: PayloadInner::Legacy { args, index },
        }
    }

    /// Wraps a Next-Gen [`CorePayload`] into a [`Payload`].
    #[must_use]
    pub const fn from_core(core: CorePayload<'call>) -> Self {
        Self {
            inner: PayloadInner::Core(core),
        }
    }

    /// Decode a string-keyed client event, params, or session field.
    ///
    /// # Errors
    /// Returns a conversion error for a missing, incompatible or refused field.
    pub fn get<T: Field>(self, key: &str) -> Result<T, ViewError> {
        match self.inner {
            PayloadInner::Legacy { args, index } => args
                .with_term_ref(index, |map| {
                    map.with_binary_map_value(key.as_bytes(), MAX_MAP_PAIRS, T::read)
                })
                .map_err(|_| ViewError::ProjectionRefused)?
                .map_err(|_| ViewError::ProjectionRefused)?
                .ok_or(ViewError::InvalidField)?,
            PayloadInner::Core(core) => core.get(key),
        }
    }

    /// Decode an atom-keyed socket assign.
    ///
    /// # Errors
    /// Returns a conversion error for a missing, incompatible or refused field.
    pub fn assign<T: Field>(self, key: &'static str) -> Result<T, ViewError> {
        match self.inner {
            PayloadInner::Legacy { args, index } => args
                .with_term_ref(index, |map| {
                    map.with_atom_map_value(&atom(key), MAX_MAP_PAIRS, T::read)
                })
                .map_err(|_| ViewError::ProjectionRefused)?
                .map_err(|_| ViewError::ProjectionRefused)?
                .ok_or(ViewError::InvalidField)?,
            PayloadInner::Core(core) => {
                let cache = FlatMapFieldCache::new();
                core.assign_cached(key, &cache)
            }
        }
    }

    #[doc(hidden)]
    pub fn __assign_cached<T: Field>(
        self,
        key: &'static str,
        cache: &FlatMapFieldCache,
    ) -> Result<T, ViewError> {
        match self.inner {
            PayloadInner::Legacy { .. } => self.assign(key),
            PayloadInner::Core(core) => core.assign_cached(key, cache),
        }
    }

    pub(crate) fn changed(self, key: &'static str) -> Result<bool, ViewError> {
        match self.inner {
            PayloadInner::Legacy { args, index } => args
                .with_term_ref(index, |map| {
                    map.with_atom_map_value(&atom("__changed__"), MAX_MAP_PAIRS, |changes| {
                        if changes
                            .as_atom()
                            .map_err(|_| ViewError::ProjectionRefused)?
                            .is_some_and(|value| value.as_str() == "nil")
                        {
                            return Ok(true);
                        }
                        if !changes.is_map().map_err(|_| ViewError::ProjectionRefused)? {
                            return Err(ViewError::InvalidField);
                        }
                        changes
                            .with_atom_map_value(&atom(key), MAX_MAP_PAIRS, |_| true)
                            .map_err(|_| ViewError::ProjectionRefused)
                            .map(|changed| changed.unwrap_or(false))
                    })
                    .map_err(|_| ViewError::ProjectionRefused)?
                    .unwrap_or(Ok(true))
                })
                .map_err(|_| ViewError::ProjectionRefused)?,
            PayloadInner::Core(core) => core.changed(key),
        }
    }
}

/// Typed assigns stored as atom-keyed values in the Phoenix socket.
/// Derive this trait for a named-field struct with `i64`, `String`, or `bool`
/// fields. Extra socket assigns are ignored during decoding.
pub trait Assigns: Sized + 'static {
    /// Decode only the fields declared by this struct.
    ///
    /// # Errors
    /// Returns the first field conversion error.
    fn decode(payload: Payload<'_>) -> Result<Self, ViewError>;
    /// Return named scalar fields for Phoenix assign updates.
    fn fields(&self) -> Vec<(&'static str, Value)>;

    #[doc(hidden)]
    fn __encode_all_core<'call>(
        &self,
        env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<RawWord, ViewError> {
        dispatch::encode_fields_fallback_core(env, self.fields())
    }

    #[doc(hidden)]
    fn __handle_event_core<'call, V: LiveView<Assigns = Self>>(
        event: V::Event,
        mut assigns: Self,
        ctx: &mut ViewCtx<'_>,
        env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<(EventOutcome, RawWord), ViewError> {
        let before = assigns.fields();
        let outcome = V::handle_event(event, &mut assigns, ctx)?;
        let diff = dispatch::updates(before, assigns.fields());
        let map_w = dispatch::encode_fields_fallback_core(env, diff)?;
        Ok((outcome, map_w))
    }

    #[doc(hidden)]
    fn __handle_info_core<'call, V: LiveView<Assigns = Self>>(
        info: V::Info,
        mut assigns: Self,
        ctx: &mut ViewCtx<'_>,
        env: &mut CoreBifEnv<'_, 'call, '_>,
    ) -> Result<RawWord, ViewError> {
        let before = assigns.fields();
        V::handle_info(info, &mut assigns, ctx)?;
        let diff = dispatch::updates(before, assigns.fields());
        dispatch::encode_fields_fallback_core(env, diff)
    }
}
/// Decode a client event by name. Derive for unit or named-field enums.
/// Unit variants also serve as atom-shaped server info messages.
pub trait LiveEvent: Sized {
    /// Decode the selected event and only its declared payload fields.
    ///
    /// # Errors
    /// Returns `UnknownEvent` or the first declared field conversion error.
    fn decode(name: &str, payload: Payload<'_>) -> Result<Self, ViewError>;
}

/// Reply policy for one client event.
pub enum EventOutcome {
    /// Do not send a client event reply.
    NoReply,
    /// Reply with string-keyed scalar pairs, converted into a map by the adapter.
    Reply(Vec<(String, Value)>),
}
/// Callback context tied to the actual Phoenix caller.
/// Connected callbacks use the channel process; a disconnected mount uses
/// Phoenix's static-render process.
pub struct ViewCtx<'a> {
    pid: &'a Pid,
    connected: bool,
    pushes: Vec<(String, Vec<(String, Value)>)>,
}
impl<'a> ViewCtx<'a> {
    /// Original caller identity. When connected, this is the channel address
    /// to which ordinary server info messages can be sent.
    pub fn pid(&self) -> &Pid {
        self.pid
    }
    /// Whether this is a connected channel mount rather than static rendering.
    pub fn connected(&self) -> bool {
        self.connected
    }
    /// Queue an ordered Phoenix push event after a successful callback.
    pub fn push_event(
        &mut self,
        name: impl Into<String>,
        payload: impl IntoIterator<Item = (impl Into<String>, Value)>,
    ) {
        self.pushes.push((
            name.into(),
            payload
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        ));
    }
}

/// Implement a synchronous view using typed assigns and event enums.
/// The callback runs on the original Phoenix caller's scheduler slot; do not
/// block it or retain borrowed payloads. No Rust process or state registry is
/// created. Unknown info messages leave the original assigns unchanged.
pub trait LiveView: Send + Sync + 'static {
    /// Route session's `dreamvm_view` key.
    const NAME: &'static str;
    /// Socket-owned typed scalar assigns.
    type Assigns: Assigns;
    /// Client event protocol.
    type Event: LiveEvent;
    /// Atom-shaped server info protocol, decoded through unit event variants.
    type Info: LiveEvent;
    /// Checked flat template for these assigns.
    fn template() -> &'static Template<Self::Assigns>;
    /// Create initial assigns. Inspect `ctx.connected()` before external effects.
    ///
    /// # Errors
    /// Returns a callback error to terminate the ordinary Phoenix callback.
    fn mount(
        params: Payload<'_>,
        session: Payload<'_>,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<Self::Assigns, ViewError>;
    /// Apply one declared client event.
    ///
    /// # Errors
    /// Returns a callback error to terminate the ordinary Phoenix callback.
    fn handle_event(
        event: Self::Event,
        assigns: &mut Self::Assigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError>;
    /// Apply one declared server message. The default leaves assigns unchanged.
    ///
    /// # Errors
    /// Returns a callback error to terminate the ordinary Phoenix callback.
    fn handle_info(
        info: Self::Info,
        assigns: &mut Self::Assigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<(), ViewError> {
        let _ = (info, assigns, ctx);
        Ok(())
    }
}

/// Common authoring imports.
pub mod prelude {
    pub use crate::{
        Assigns, CorePayload, EventOutcome, LiveEvent, LiveView, Payload, Template, Value, ViewCtx,
        ViewError, heex, register_live_view,
    };
}

/// Publish immutable callback metadata for a view. Socket terms remain state.
#[macro_export]
macro_rules! register_live_view {
    ($view:ty) => {
        $crate::inventory::submit! { $crate::__private::Registration::of::<$view>() }
    };
}
#[doc(hidden)]
pub mod __private {
    pub use crate::dispatch::Registration;
    pub use dreamvm_native::__private::core_bif::CoreBifEnv;
    pub use dreamvm_native::__private::core_word::RawWord;
    pub use dreamvm_native::__private::nif::core_codec::FlatMapFieldCache;

    #[inline(always)]
    pub fn encode_assign_field<'call, F: crate::Field>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        val: &F,
    ) -> Result<RawWord, crate::ViewError> {
        val.encode_core(env)
    }

    pub fn alloc_presorted_atom_map<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        keys: &[RawWord],
        vals: &[RawWord],
    ) -> Result<RawWord, crate::ViewError> {
        let len = keys.len();
        if len != vals.len() {
            return Err(crate::ViewError::ProjectionRefused);
        }
        if len <= super::MAX_FLATMAP_ARITY {
            let mut ks = [RawWord::nil(); super::MAX_FLATMAP_ARITY];
            let mut vs = [RawWord::nil(); super::MAX_FLATMAP_ARITY];
            let (Some(k_sub), Some(v_sub)) = (ks.get_mut(..len), vs.get_mut(..len)) else {
                return Err(crate::ViewError::ProjectionRefused);
            };
            for ((dk, dv), (&sk, &sv)) in k_sub
                .iter_mut()
                .zip(v_sub.iter_mut())
                .zip(keys.iter().zip(vals.iter()))
            {
                *dk = sk;
                *dv = sv;
            }
            sort_atom_kv_in_place(k_sub, v_sub);
            if k_sub.array_windows::<2>().any(|[a, b]| a == b) {
                let mut dedup_k = [RawWord::nil(); super::MAX_FLATMAP_ARITY];
                let mut dedup_v = [RawWord::nil(); super::MAX_FLATMAP_ARITY];
                let mut uniq = 0usize;
                for (&k, &v) in k_sub.iter().zip(v_sub.iter()) {
                    if uniq > 0
                        && let (Some(pk), Some(pv)) =
                            (dedup_k.get(uniq - 1), dedup_v.get_mut(uniq - 1))
                        && *pk == k
                    {
                        *pv = v;
                        continue;
                    }
                    if let (Some(sk), Some(sv)) = (dedup_k.get_mut(uniq), dedup_v.get_mut(uniq)) {
                        *sk = k;
                        *sv = v;
                        uniq += 1;
                    }
                }
                let (Some(uk), Some(uv)) = (dedup_k.get(..uniq), dedup_v.get(..uniq)) else {
                    return Err(crate::ViewError::ProjectionRefused);
                };
                return emit_sorted_atom_flatmap(env, uk, uv);
            }
            emit_sorted_atom_flatmap(env, k_sub, v_sub)
        } else {
            let mut root = super::alloc_empty_hamt_raw(&mut env.ctx.heap);
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                root = super::hamt_insert_raw(&mut env.ctx.heap, root, k, v)
                    .map_err(|_| crate::ViewError::ProjectionRefused)?;
            }
            Ok(root)
        }
    }

    #[inline]
    fn sort_atom_kv_in_place(k_sub: &mut [RawWord], v_sub: &mut [RawWord]) {
        let mut i = 1usize;
        while i < k_sub.len() {
            let mut j = i;
            while j > 0 {
                if let (Some((k_left, k_right)), Some((v_left, v_right))) =
                    (k_sub.split_at_mut_checked(j), v_sub.split_at_mut_checked(j))
                    && let (Some(ka), Some(kb), Some(va), Some(vb)) = (
                        k_left.last_mut(),
                        k_right.first_mut(),
                        v_left.last_mut(),
                        v_right.first_mut(),
                    )
                    && (*kb).immediate_key_cmp(*ka).is_lt()
                {
                    core::mem::swap(ka, kb);
                    core::mem::swap(va, vb);
                    j -= 1;
                    continue;
                }
                break;
            }
            i += 1;
        }
    }

    #[inline]
    fn emit_sorted_atom_flatmap<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        k_sub: &[RawWord],
        v_sub: &[RawWord],
    ) -> Result<RawWord, crate::ViewError> {
        let len = k_sub.len();
        let flags = super::compute_key_tuple_flags(k_sub);
        let any_key_ov = k_sub
            .iter()
            .any(|w| (w.0 & super::TAG_MASK) == super::TAG_OVERFLOW);
        let kt_total = 1 + len;
        let top = env.ctx.heap.young_top;
        let keys_tuple = if !any_key_ov
            && let Some(end) = top.checked_add(kt_total)
            && let Some(dst) = env.ctx.heap.young.get_mut(top..end)
            && let Some((hdr_slot, key_slots)) = dst.split_first_mut()
        {
            *hdr_slot = RawWord::key_tuple_header(len, flags);
            for (slot, &k) in key_slots.iter_mut().zip(k_sub.iter()) {
                *slot = k;
            }
            env.ctx.heap.young_top = end;
            RawWord::direct(super::TAG_BOXED, super::SPACE_YOUNG, top)
        } else {
            env.ctx.heap.overflow_mut().alloc_key_tuple(flags, k_sub)
        };

        let any_fm_ov = (keys_tuple.0 & super::TAG_MASK) == super::TAG_OVERFLOW
            || v_sub
                .iter()
                .any(|w| (w.0 & super::TAG_MASK) == super::TAG_OVERFLOW);
        let fm_total = 2 + len;
        let fm_top = env.ctx.heap.young_top;
        if !any_fm_ov
            && let Some(end) = fm_top.checked_add(fm_total)
            && let Some(dst) = env.ctx.heap.young.get_mut(fm_top..end)
            && let Some(([hdr_slot, kt_slot], val_slots)) = dst.split_first_chunk_mut::<2>()
        {
            *hdr_slot = RawWord::flatmap_header(len, flags);
            *kt_slot = keys_tuple;
            for (slot, &v) in val_slots.iter_mut().zip(v_sub.iter()) {
                *slot = v;
            }
            env.ctx.heap.young_top = end;
            Ok(RawWord::direct(
                super::TAG_BOXED,
                super::SPACE_YOUNG,
                fm_top,
            ))
        } else {
            Ok(env
                .ctx
                .heap
                .overflow_mut()
                .alloc_flatmap(flags, keys_tuple, v_sub))
        }
    }

    pub(crate) fn encode_unsorted_atom_pairs<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        pairs: &[(RawWord, RawWord)],
    ) -> Result<RawWord, crate::ViewError> {
        let len = pairs.len();
        if len <= super::MAX_FLATMAP_ARITY {
            let mut ks = [RawWord::nil(); super::MAX_FLATMAP_ARITY];
            let mut vs = [RawWord::nil(); super::MAX_FLATMAP_ARITY];
            let (Some(k_sub), Some(v_sub)) = (ks.get_mut(..len), vs.get_mut(..len)) else {
                return Err(crate::ViewError::ProjectionRefused);
            };
            for ((dk, dv), &(sk, sv)) in k_sub.iter_mut().zip(v_sub.iter_mut()).zip(pairs.iter()) {
                *dk = sk;
                *dv = sv;
            }
            alloc_presorted_atom_map(env, k_sub, v_sub)
        } else {
            let mut root = super::alloc_empty_hamt_raw(&mut env.ctx.heap);
            for &(k, v) in pairs {
                root = super::hamt_insert_raw(&mut env.ctx.heap, root, k, v)
                    .map_err(|_| crate::ViewError::ProjectionRefused)?;
            }
            Ok(root)
        }
    }
}

/// The committed generic adapter source.
pub const ADAPTER_EX: &str = include_str!("../sources/dreamvm_liveview_adapter.ex");
/// The committed generic adapter bytecode, compiled with the pinned toolchain.
pub const ADAPTER_BEAM: &[u8] = include_bytes!("../fixtures/Elixir.DreamVM.LiveView.Adapter.beam");
/// BEAM module name for the generic adapter.
pub const ADAPTER_MODULE: &str = "Elixir.DreamVM.LiveView.Adapter";
