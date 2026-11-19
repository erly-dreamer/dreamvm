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
use dreamvm_native::__private::core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_native::__private::core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw, alloc_flatmap_with_descriptor_raw,
};
use dreamvm_native::__private::core_heap::hamt::{alloc_empty_hamt_raw, hamt_get, hamt_insert_raw};
use dreamvm_native::__private::core_heap::region::{
    OffHeapBinTable, TurnRead, compute_key_tuple_flags,
};
use dreamvm_native::__private::core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, BrandWord, HDR_FLATMAP, HDR_HAMT_NODE, HDR_KEY_TUPLE,
    HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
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

/// Direct zero-closure borrowed map reader over `TurnRead` (`HDR_FLATMAP` + `HDR_HAMT_NODE`).
#[derive(Clone, Copy)]
pub struct CorePayload<'a> {
    spaces: [&'a [RawWord]; 4],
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
            bins,
            atoms,
            root,
        }
    }

    #[inline(always)]
    fn turn_read(&self) -> TurnRead<'a, 'a> {
        TurnRead::new(self.spaces, self.bins)
    }

    fn map_header_subtag(&self, read: &TurnRead<'a, 'a>, word: RawWord) -> Option<(u64, usize)> {
        if word.tag() != TAG_BOXED {
            return None;
        }
        let s = read.space_slice(word.0);
        let idx = word.ptr_index();
        let hdr = s.get(idx)?.0;
        let sub = hdr & HDR_SUBTAG_MASK;
        if sub == HDR_FLATMAP || sub == HDR_HAMT_NODE {
            Some((sub, idx))
        } else {
            None
        }
    }

    /// Decodes an atom-keyed assign using a 1-slot `FlatMapFieldCache` (`HDR_KEY_TUPLE` IC),
    /// falling back to `O(1)` `hamt_get` when the socket map exceeds 32 keys.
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
        let Some((sub, _)) = self.map_header_subtag(&read, self.root) else {
            return Err(ViewError::InvalidField);
        };
        let atom_id = lookup_atom_existing(self.atoms, key).ok_or(ViewError::InvalidField)?;
        let map_bw = BrandWord::from_raw_unchecked_brand(self.root);
        let val_bw = if sub == HDR_FLATMAP {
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
        };
        T::read_core(&read, val_bw, self.atoms)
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
        let Some((sub, idx)) = self.map_header_subtag(&read, self.root) else {
            return Err(ViewError::InvalidField);
        };
        let needle = key.as_bytes();
        let val_raw = if sub == HDR_FLATMAP {
            let s = read.space_slice(self.root.0);
            let hdr = s.get(idx).ok_or(ViewError::InvalidField)?.0;
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_MAP_PAIRS {
                return Err(ViewError::ProjectionRefused);
            }
            if arity == 0 {
                return Err(ViewError::InvalidField);
            }
            let kt = *s.get(idx + 1).ok_or(ViewError::InvalidField)?;
            let ks = read.space_slice(kt.0);
            let kt_idx = kt.ptr_index();
            if (ks.get(kt_idx).ok_or(ViewError::InvalidField)?.0 & HDR_SUBTAG_MASK) != HDR_KEY_TUPLE
            {
                return Err(ViewError::InvalidField);
            }
            let keys = ks
                .get(kt_idx + 1..kt_idx + 1 + arity)
                .ok_or(ViewError::InvalidField)?;
            let vals = s
                .get(idx + 2..idx + 2 + arity)
                .ok_or(ViewError::InvalidField)?;
            let mut found = None;
            for (&k_raw, &v_raw) in keys.iter().zip(vals.iter()) {
                let k_bw = BrandWord::from_raw_unchecked_brand(k_raw);
                if let Some(bin) = read_binary(&read, k_bw)
                    && bin.as_slice() == needle
                {
                    found = Some(v_raw);
                    break;
                }
            }
            found.ok_or(ViewError::InvalidField)?
        } else {
            hamt_lookup_binary_bounded(&read, self.root, needle)?.ok_or(ViewError::InvalidField)?
        };
        T::read_core(
            &read,
            BrandWord::from_raw_unchecked_brand(val_raw),
            self.atoms,
        )
    }

    pub(crate) fn changed(self, key: &'static str) -> Result<bool, ViewError> {
        let read = self.turn_read();
        let Some((sub, _)) = self.map_header_subtag(&read, self.root) else {
            return Err(ViewError::InvalidField);
        };
        let Some(changed_atom) = lookup_atom_existing(self.atoms, "__changed__") else {
            return Ok(true);
        };
        let map_bw = BrandWord::from_raw_unchecked_brand(self.root);
        let changes_opt = if sub == HDR_FLATMAP {
            let cache = FlatMapFieldCache::new();
            cache
                .get_atom_field(&read, map_bw, changed_atom)
                .map_err(|_| ViewError::InvalidField)?
        } else {
            hamt_get(
                &read,
                map_bw,
                BrandWord::from_raw_unchecked_brand(RawWord::atom(changed_atom)),
            )
        };
        let Some(changes_bw) = changes_opt else {
            return Ok(true);
        };
        if let Some(a_id) = changes_bw.as_atom()
            && lookup_atom_existing(self.atoms, "nil") == Some(a_id)
        {
            return Ok(true);
        }
        let Some((c_sub, _)) = self.map_header_subtag(&read, changes_bw.raw()) else {
            return Err(ViewError::InvalidField);
        };
        let Some(field_atom) = lookup_atom_existing(self.atoms, key) else {
            return Ok(false);
        };
        let present = if c_sub == HDR_FLATMAP {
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
    read: &TurnRead<'a, 'a>,
    mut node: RawWord,
    needle: &[u8],
) -> Result<Option<RawWord>, ViewError> {
    let hash = binary_hamt_hash32(needle);
    let mut shift = 0u32;
    let mut examined = 0usize;
    loop {
        if (node.0 & TAG_MASK) != TAG_BOXED {
            return Ok(None);
        }
        let Some(tail) = read.space_slice(node.0).get((node.0 >> 5) as usize..) else {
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
                if (leaf.0 & TAG_MASK) != TAG_CONS {
                    continue;
                }
                let Some(kv) = read
                    .space_slice(leaf.0)
                    .get((leaf.0 >> 5) as usize..)
                    .and_then(|s| s.get(..2))
                else {
                    continue;
                };
                if let Some(bin) = read_binary(read, BrandWord::from_raw_unchecked_brand(kv[0]))
                    && bin.as_slice() == needle
                {
                    return Ok(Some(kv[1]));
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
        if (entry.0 & TAG_MASK) == TAG_CONS {
            examined += 1;
            if examined > MAX_MAP_PAIRS {
                return Err(ViewError::ProjectionRefused);
            }
            let Some(kv) = read
                .space_slice(entry.0)
                .get((entry.0 >> 5) as usize..)
                .and_then(|s| s.get(..2))
            else {
                return Err(ViewError::InvalidField);
            };
            return if let Some(bin) = read_binary(read, BrandWord::from_raw_unchecked_brand(kv[0]))
                && bin.as_slice() == needle
            {
                Ok(Some(kv[1]))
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
            let flags = super::compute_key_tuple_flags(keys);
            let any_key_ov = keys
                .iter()
                .any(|w| (w.0 & super::TAG_MASK) == super::TAG_OVERFLOW);
            let kt_total = 1 + len;
            let top = env.ctx.heap.young_top;
            let keys_tuple = if !any_key_ov
                && let Some(end) = top.checked_add(kt_total)
                && let Some(dst) = env.ctx.heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::key_tuple_header(len, flags);
                dst[1..].copy_from_slice(keys);
                env.ctx.heap.young_top = end;
                RawWord::direct(super::TAG_BOXED, super::SPACE_YOUNG, top)
            } else {
                env.ctx.heap.overflow_mut().alloc_key_tuple(flags, keys)
            };
            super::alloc_flatmap_with_descriptor_raw(&mut env.ctx.heap, flags, keys_tuple, vals)
                .map_err(|_| crate::ViewError::ProjectionRefused)
        } else {
            let mut root = super::alloc_empty_hamt_raw(&mut env.ctx.heap);
            for (&k, &v) in keys.iter().zip(vals.iter()) {
                root = super::hamt_insert_raw(&mut env.ctx.heap, root, k, v)
                    .map_err(|_| crate::ViewError::ProjectionRefused)?;
            }
            Ok(root)
        }
    }

    pub(crate) fn encode_unsorted_atom_pairs<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        pairs: &[(RawWord, RawWord)],
    ) -> Result<RawWord, crate::ViewError> {
        if pairs.len() <= super::MAX_FLATMAP_ARITY {
            super::alloc_flatmap_pairs_raw(&mut env.ctx.heap, pairs)
                .map_err(|_| crate::ViewError::ProjectionRefused)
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
