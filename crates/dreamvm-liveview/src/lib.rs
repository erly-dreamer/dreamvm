//! Typed Rust LiveViews on Phoenix's original socket process.
//!
//! Phoenix owns assigns, lifecycle, navigation and DOM diffs. Rust callbacks
//! decode bounded declared fields and prepare escaped structural dynamics.
//! Stateless components and keyed rows are ordinary Phoenix render values, and
//! a [`LiveStream`] hands rows rendered once in Rust to Phoenix's own streams;
//! no Rust state registry or second DOM protocol is created.
//!
//! ```
//! use dreamvm_liveview::{Assigns, ProjectionBudget, heex};
//! #[derive(Assigns)]
//! struct Counter { count: i64 }
//! let template = heex!(Counter, "<p>{@count}</p>");
//! let html = template
//!     .render_html(&Counter { count: 42 }, &ProjectionBudget::default())
//!     .unwrap();
//! assert_eq!(html, "<p>42</p>");
//! ```
//!
//! Unknown template fields fail at Rust compile time:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { count: i64 }
//! let _ = heex!(Assigns, "<p>{@missing}</p>");
//! ```
//!
//! Quoted partial attribute interpolation is rejected at compile time:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { label: String }
//! let _ = heex!(Assigns, "<div class=\"{@label}\">value</div>");
//! ```
//!
//! Raw-text elements use a different language and are rejected:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { label: String }
//! let _ = heex!(Assigns, "<script>{@label}</script>");
//! ```

#![forbid(unsafe_code)]

extern crate self as dreamvm_liveview;

mod budget;
mod dispatch;
mod field;
pub mod html;
mod native_codec;
mod render;
mod view;

pub use budget::{Limits, MapLookupBudget, ProjectionBudget};
pub use dreamvm_liveview_macro::{Assigns, Field, LiveEvent, heex, heex_svg};
pub use field::{Field, Value};
pub use html::{
    AttributeHref, AttributeNumber, AttributeText, ExternalUrl, Href, InternalRoute, SvgNumber,
    SvgPath, SvgPathError, Translate, ViewBox,
};
#[doc(hidden)]
pub use inventory;
pub use render::{
    Component, ComponentAssigns, Dynamic, KeyedRows, LiveStream, RenderField, RowKey, StreamKey,
    StreamRow, Template,
};
pub use view::{
    EventOutcome, FlashOp, HostAssign, LiveView, LiveViewError, MAX_STREAM_DOM_ID_BYTES, MountCtx,
    Never, NoEvent, NoInfo, StreamInsert, ViewCtx, ViewEffects, ViewReady, ViewStep,
};

use dreamvm::__private::core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm::__private::core_heap::flatmap::{MAX_FLATMAP_ARITY, find_atom_key_fast};
use dreamvm::__private::core_heap::hamt::{binary_key_hash, immediate_key_hash};
use dreamvm::__private::core_heap::region::{OffHeapBinTable, TurnRead};
use dreamvm::__private::core_word::{
    AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, TAG_BOXED, TAG_CONS, TAG_MASK,
    TAG_TUPLE,
};
use dreamvm::prelude::{Atom, atom};

/// Maximum candidate pairs examined by one synchronous field lookup.
pub const MAX_MAP_PAIRS: usize = 4096;

/// Callback, conversion or admission failure. Malformed wire input raises
/// `badarg`; budget and allocation refusals raise `system_limit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewError {
    /// No immutable registration has this route key.
    UnknownView,
    /// Unknown event or server-message tag.
    UnknownEvent,
    /// A scoped source projection was refused.
    ProjectionRefused,
    /// A required value has the wrong shape or is missing.
    InvalidField,
    /// Structural content does not match its compiled HTML/SVG/text-only context.
    InvalidContext,
    /// A complete operation cannot fit its declared work/output bounds.
    LimitExceeded,
    /// A fallible container reservation was refused.
    AllocationRefused,
    /// Row identity is repeated within a collection.
    DuplicateKey,
    /// A navigation value is not a safe internal path.
    InvalidRoute,
    /// More than one navigation was selected.
    MultipleNavigation,
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnknownView => "no registered Rust LiveView matches route key",
            Self::UnknownEvent => "unrecognized client event or server info message tag",
            Self::ProjectionRefused => "scoped BEAM term projection refused",
            Self::InvalidField => "missing or ill-typed LiveView field",
            Self::InvalidContext => {
                "template fragment rendered in incompatible HTML/SVG/text context"
            }
            Self::LimitExceeded => "LiveView turn exceeded configured projection or render budget",
            Self::AllocationRefused => "fallible container allocation refused",
            Self::DuplicateKey => "duplicate keyed-row ID in LiveView collection",
            Self::InvalidRoute => {
                "navigation target must be a relative internal path starting with '/'"
            }
            Self::MultipleNavigation => {
                "at most one push_patch or push_navigate is allowed per turn"
            }
        })
    }
}
impl std::error::Error for ViewError {}

/// Iterative proper-list traversal failure.
#[derive(Debug)]
pub enum ListVisitError<E> {
    /// Visitor returned an error.
    Visitor(E),
    /// List length exceeded `max_items`.
    Limit,
    /// Value was not a proper list.
    NotProperList,
    /// Backing heap words were invalid.
    Projection,
}

impl<E: std::fmt::Display> std::fmt::Display for ListVisitError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Visitor(err) => write!(f, "list visitor failed: {err}"),
            Self::Limit => f.write_str("list length exceeded configured item limit"),
            Self::NotProperList => f.write_str("expected a proper BEAM list"),
            Self::Projection => f.write_str("scoped BEAM list projection refused"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for ListVisitError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Visitor(err) => Some(err),
            Self::Limit | Self::NotProperList | Self::Projection => None,
        }
    }
}

/// Borrowed child value view directly over `TurnRead` and `OverflowScratch`.
#[derive(Clone, Copy)]
pub struct MapValueRef<'a> {
    spaces: [&'a [RawWord]; 4],
    overflow: &'a [RawWord],
    bins: &'a OffHeapBinTable,
    atoms: &'a AtomTable,
    raw: RawWord,
}

impl<'a> MapValueRef<'a> {
    #[inline(always)]
    fn child(&self, raw: RawWord) -> Self {
        Self {
            spaces: self.spaces,
            overflow: self.overflow,
            bins: self.bins,
            atoms: self.atoms,
            raw,
        }
    }

    #[inline(always)]
    fn turn_read(&self) -> TurnRead<'a, 'a> {
        TurnRead::new(self.spaces, self.bins)
    }

    /// Whether this value is a BEAM map (`FlatMap` or `HAMT`).
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if a boxed pointer is invalid.
    pub fn is_map(&self) -> Result<bool, ViewError> {
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Ok(false);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        let sub = hdr & HDR_SUBTAG_MASK;
        Ok(sub == HDR_FLATMAP || sub == HDR_HAMT_NODE)
    }

    /// Read a signed integer within Rust's full `i64` range (`TAG_SMALL` or 1-limb `HDR_BIG_INT`).
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if a boxed pointer is invalid.
    pub fn as_i64(&self) -> Result<Option<i64>, ViewError> {
        if let Some(small) = self.raw.as_small() {
            return Ok(Some(small));
        }
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Ok(None);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return Ok(None);
        }
        let neg = RawWord::big_int_is_negative(hdr);
        let n = RawWord::header_payload(hdr);
        if n == 0 {
            return Ok(Some(0));
        }
        if n > 1 {
            return Ok(None);
        }
        let limb = tail.get(1).ok_or(ViewError::ProjectionRefused)?.0;
        if !neg {
            Ok(i64::try_from(limb).ok())
        } else if limb == (1u64 << 63) {
            Ok(Some(i64::MIN))
        } else {
            Ok(i64::try_from(limb).ok().map(|v| -v))
        }
    }

    /// Read an unsigned integer within Rust's full `u64` range (`TAG_SMALL` or 1-limb non-negative `HDR_BIG_INT`).
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if a boxed pointer is invalid.
    pub fn as_u64(&self) -> Result<Option<u64>, ViewError> {
        if let Some(small) = self.raw.as_small() {
            return Ok(u64::try_from(small).ok());
        }
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Ok(None);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_BIG_INT {
            return Ok(None);
        }
        if RawWord::big_int_is_negative(hdr) {
            return Ok(None);
        }
        let n = RawWord::header_payload(hdr);
        if n == 0 {
            return Ok(Some(0));
        }
        if n > 1 {
            return Ok(None);
        }
        let limb = tail.get(1).ok_or(ViewError::ProjectionRefused)?.0;
        Ok(Some(limb))
    }

    /// Read a finite IEEE-754 floating-point value (`HDR_FLOAT`).
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if a boxed pointer is invalid or a boxed float is non-finite.
    pub fn as_f64(&self) -> Result<Option<f64>, ViewError> {
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Ok(None);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_FLOAT {
            return Ok(None);
        }
        let bits = tail.get(1).ok_or(ViewError::ProjectionRefused)?.0;
        let value = f64::from_bits(bits);
        if !value.is_finite() {
            return Err(ViewError::ProjectionRefused);
        }
        Ok(Some(value))
    }

    /// Resolve an immediate atom without interning new atoms.
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if an atom index is absent from the VM table.
    pub fn as_atom(&self) -> Result<Option<Atom>, ViewError> {
        let Some(id) = self.raw.as_atom() else {
            return Ok(None);
        };
        let name = self.atoms.resolve(id).ok_or(ViewError::ProjectionRefused)?;
        let atom = Atom::from_utf8(name.as_bytes()).map_err(|_| ViewError::ProjectionRefused)?;
        Ok(Some(atom))
    }

    /// Return the arity of a tuple, or `Ok(None)` for non-tuple values.
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if a tuple pointer is invalid.
    pub fn tuple_arity(&self) -> Result<Option<usize>, ViewError> {
        if self.raw.0 == EMPTY_TUPLE_RAW {
            return Ok(Some(0));
        }
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_TUPLE)? else {
            return Ok(None);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(ViewError::ProjectionRefused);
        }
        let arity = RawWord::header_payload(hdr);
        if tail.len() < 1 + arity {
            return Err(ViewError::ProjectionRefused);
        }
        Ok(Some(arity))
    }

    /// Borrow 0-based element `index` of a tuple.
    ///
    /// # Errors
    /// Returns [`ViewError::ProjectionRefused`] if a tuple pointer is invalid.
    pub fn with_tuple_element<R>(
        &self,
        index: usize,
        f: impl FnOnce(MapValueRef<'_>) -> R,
    ) -> Result<Option<R>, ViewError> {
        if self.raw.0 == EMPTY_TUPLE_RAW {
            return Ok(None);
        }
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_TUPLE)? else {
            return Ok(None);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(ViewError::ProjectionRefused);
        }
        let arity = RawWord::header_payload(hdr);
        let elems = tail.get(1..1 + arity).ok_or(ViewError::ProjectionRefused)?;
        let Some(&elem) = elems.get(index) else {
            return Ok(None);
        };
        Ok(Some(f(self.child(elem))))
    }

    /// Lend whole-byte binary bytes after enforcing `max_bytes` before any copy.
    ///
    /// Non-binary and partial-byte bitstrings return `Ok(None)`. Oversized whole-byte
    /// binaries return `Err(ViewError::LimitExceeded)` before allocating.
    ///
    /// # Errors
    /// Returns [`ViewError::LimitExceeded`], [`ViewError::AllocationRefused`], or [`ViewError::ProjectionRefused`].
    pub fn with_binary_bytes_bounded<R>(
        &self,
        max_bytes: usize,
        read_fn: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, ViewError> {
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Ok(None);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let total = RawWord::header_payload(hdr);
                let data_words = total.div_ceil(8);
                let words = tail
                    .get(1..1 + data_words)
                    .ok_or(ViewError::ProjectionRefused)?;
                if total > max_bytes {
                    return Err(ViewError::LimitExceeded);
                }
                lend_heap_bin_window(words, total, 0, total, read_fn).map(Some)
            }
            HDR_REFC_BIN => {
                let total = RawWord::header_payload(hdr);
                let bin_id = tail.get(1).ok_or(ViewError::ProjectionRefused)?.0 as u32;
                let slice = self
                    .bins
                    .get_slice(bin_id, total)
                    .ok_or(ViewError::ProjectionRefused)?;
                if total > max_bytes {
                    return Err(ViewError::LimitExceeded);
                }
                Ok(Some(read_fn(slice)))
            }
            HDR_SUB_BIN => {
                let sub = tail.get(..4).ok_or(ViewError::ProjectionRefused)?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem != 0 {
                    return Ok(None);
                }
                let orig = sub[1];
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                let needed_bits = byte_off
                    .checked_mul(8)
                    .and_then(|b| b.checked_add(usize::from(bit_off_rem)))
                    .and_then(|b| b.checked_add(byte_len.checked_mul(8)?))
                    .ok_or(ViewError::ProjectionRefused)?;
                let root = resolve_root_bin(&read, self.overflow, self.bins, orig, needed_bits)?;
                if byte_len > max_bytes {
                    return Err(ViewError::LimitExceeded);
                }
                if bit_off_rem == 0 {
                    let end = byte_off + byte_len;
                    match root {
                        ResolvedRootBin::Slice(full) => {
                            let window = full
                                .get(byte_off..end)
                                .ok_or(ViewError::ProjectionRefused)?;
                            Ok(Some(read_fn(window)))
                        }
                        ResolvedRootBin::HeapWords { words, total } => {
                            lend_heap_bin_window(words, total, byte_off, end, read_fn).map(Some)
                        }
                    }
                } else {
                    if byte_len == 0 {
                        return Ok(Some(read_fn(&[])));
                    }
                    let mut out = Vec::new();
                    out.try_reserve(byte_len)
                        .map_err(|_| ViewError::AllocationRefused)?;
                    let shift = bit_off_rem;
                    let rshift = 8 - shift;
                    let mut prev = root.byte_at(byte_off).ok_or(ViewError::ProjectionRefused)?;
                    for i in 0..byte_len {
                        let next = root
                            .byte_at(byte_off + i + 1)
                            .ok_or(ViewError::ProjectionRefused)?;
                        out.push((prev << shift) | (next >> rshift));
                        prev = next;
                    }
                    Ok(Some(read_fn(&out)))
                }
            }
            _ => Ok(None),
        }
    }

    /// Iteratively visit at most `max_items` elements of a proper list with `O(1)` stack space.
    ///
    /// # Errors
    /// Returns [`ListVisitError`] on improper lists, item-limit breach, invalid pointers, or visitor failure.
    pub fn try_for_each_list<E>(
        &self,
        max_items: usize,
        mut visit: impl FnMut(usize, MapValueRef<'_>) -> Result<(), E>,
    ) -> Result<usize, ListVisitError<E>> {
        let read = self.turn_read();
        let mut cur = self.raw;
        let mut count = 0usize;
        while !cur.is_nil() {
            let tail = object_tail_checked(&read, self.overflow, cur, TAG_CONS)
                .map_err(|_| ListVisitError::Projection)?
                .ok_or(ListVisitError::NotProperList)?;
            let [head, next] = tail.first_chunk::<2>().ok_or(ListVisitError::Projection)?;
            if count >= max_items {
                return Err(ListVisitError::Limit);
            }
            visit(count, self.child(*head)).map_err(ListVisitError::Visitor)?;
            count += 1;
            cur = *next;
        }
        Ok(count)
    }

    /// Look up an atom key in a map, charging the admitted candidate cohort to `work`.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] if `self` is not a map, [`ViewError::LimitExceeded`] if `work` refuses
    /// the cohort, or [`ViewError::ProjectionRefused`] if backing words are invalid.
    pub fn with_atom_map_value_budgeted<R>(
        &self,
        key: &Atom,
        work: &MapLookupBudget,
        read_fn: impl FnOnce(MapValueRef<'_>) -> R,
    ) -> Result<Option<R>, ViewError> {
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Err(ViewError::InvalidField);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        let sub = hdr & HDR_SUBTAG_MASK;
        if sub == HDR_FLATMAP {
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_FLATMAP_ARITY {
                return Err(ViewError::ProjectionRefused);
            }
            work.admit(arity)?;
            if arity == 0 {
                return Ok(None);
            }
            let kt = *tail.get(1).ok_or(ViewError::ProjectionRefused)?;
            let ks_tail = object_tail_checked(&read, self.overflow, kt, TAG_TUPLE)?
                .ok_or(ViewError::ProjectionRefused)?;
            let kt_hdr = ks_tail.first().ok_or(ViewError::ProjectionRefused)?.0;
            if (kt_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(kt_hdr) != arity {
                return Err(ViewError::ProjectionRefused);
            }
            let keys = ks_tail
                .get(1..1 + arity)
                .ok_or(ViewError::ProjectionRefused)?;
            let vals = tail.get(2..2 + arity).ok_or(ViewError::ProjectionRefused)?;
            let Some(atom_id) = lookup_atom_existing(self.atoms, key.as_str()) else {
                return Ok(None);
            };
            let Some(idx) = find_atom_key_fast(keys, RawWord::atom(atom_id)) else {
                return Ok(None);
            };
            let val = *vals.get(idx).ok_or(ViewError::ProjectionRefused)?;
            Ok(Some(read_fn(self.child(val))))
        } else if sub == HDR_HAMT_NODE {
            let Some(atom_id) = lookup_atom_existing(self.atoms, key.as_str()) else {
                work.admit(0)?;
                return Ok(None);
            };
            let val = hamt_lookup_atom_budgeted(
                &read,
                self.overflow,
                self.raw,
                RawWord::atom(atom_id),
                work,
            )?;
            Ok(val.map(|w| read_fn(self.child(w))))
        } else {
            Err(ViewError::InvalidField)
        }
    }

    /// Look up a UTF-8/binary key in a map, charging the admitted candidate cohort to `work`.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] if `self` is not a map, [`ViewError::LimitExceeded`] if `work` refuses
    /// the cohort, or [`ViewError::ProjectionRefused`] if backing words are invalid.
    pub fn with_binary_map_value_budgeted<R>(
        &self,
        needle: &[u8],
        work: &MapLookupBudget,
        read_fn: impl FnOnce(MapValueRef<'_>) -> R,
    ) -> Result<Option<R>, ViewError> {
        let read = self.turn_read();
        let Some(tail) = object_tail_checked(&read, self.overflow, self.raw, TAG_BOXED)? else {
            return Err(ViewError::InvalidField);
        };
        let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
        let sub = hdr & HDR_SUBTAG_MASK;
        if sub == HDR_FLATMAP {
            let arity = RawWord::header_payload(hdr);
            if arity > MAX_FLATMAP_ARITY {
                return Err(ViewError::ProjectionRefused);
            }
            work.admit(arity)?;
            if arity == 0 {
                return Ok(None);
            }
            let kt = *tail.get(1).ok_or(ViewError::ProjectionRefused)?;
            let ks_tail = object_tail_checked(&read, self.overflow, kt, TAG_TUPLE)?
                .ok_or(ViewError::ProjectionRefused)?;
            let kt_hdr = ks_tail.first().ok_or(ViewError::ProjectionRefused)?.0;
            if (kt_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(kt_hdr) != arity {
                return Err(ViewError::ProjectionRefused);
            }
            let keys = ks_tail
                .get(1..1 + arity)
                .ok_or(ViewError::ProjectionRefused)?;
            let vals = tail.get(2..2 + arity).ok_or(ViewError::ProjectionRefused)?;
            for (&k_raw, &v_raw) in keys.iter().zip(vals.iter()) {
                if binary_key_eq(&read, self.overflow, self.bins, k_raw, needle)? {
                    return Ok(Some(read_fn(self.child(v_raw))));
                }
            }
            Ok(None)
        } else if sub == HDR_HAMT_NODE {
            let val = hamt_lookup_binary_budgeted(
                &read,
                self.overflow,
                self.bins,
                self.raw,
                needle,
                work,
            )?;
            Ok(val.map(|w| read_fn(self.child(w))))
        } else {
            Err(ViewError::InvalidField)
        }
    }
}

/// Scoped map argument carrying the active phase [`ProjectionBudget`].
/// Extra socket fields are not decoded.
#[derive(Clone, Copy)]
pub struct Payload<'call> {
    value: MapValueRef<'call>,
    budget: &'call ProjectionBudget,
}

impl<'call> Payload<'call> {
    /// View argument `root`, a word addressing the spaces lent by `turn`.
    pub(crate) const fn from_turn(
        turn: &dispatch::TurnArgs<'call>,
        root: RawWord,
        budget: &'call ProjectionBudget,
    ) -> Self {
        Self {
            value: MapValueRef {
                spaces: turn.spaces,
                overflow: turn.overflow,
                bins: turn.bins,
                atoms: turn.atoms,
                raw: root,
            },
            budget,
        }
    }

    #[inline(always)]
    pub(crate) const fn value_ref(self) -> MapValueRef<'call> {
        self.value
    }

    /// Borrow the active phase budget carried by this payload.
    #[must_use]
    pub const fn budget(self) -> &'call ProjectionBudget {
        self.budget
    }

    /// Reject non-map payloads, including records with only optional fields.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for non-map input or [`ViewError::ProjectionRefused`] for an invalid source.
    pub fn ensure_map(self) -> Result<(), ViewError> {
        if self.value.is_map()? {
            Ok(())
        } else {
            Err(ViewError::InvalidField)
        }
    }

    /// Decode one string-keyed browser parameter using this payload's phase budget.
    /// Browser numbers arrive as strings; parsing into native integers is an explicit handler decision.
    ///
    /// # Errors
    /// Returns the selected [`Field`] error or a typed aggregate/candidate projection refusal.
    pub fn get<T: Field>(self, key: &str) -> Result<T, ViewError> {
        self.get_with_budget(key, self.budget)
    }

    /// Decode one required string-keyed browser parameter as UTF-8 text.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] if missing or non-string, or a typed projection refusal.
    pub fn get_str(self, key: &str) -> Result<String, ViewError> {
        self.get::<String>(key)
    }

    /// Decode one string-keyed browser parameter under an explicit [`ProjectionBudget`].
    ///
    /// # Errors
    /// Returns the selected [`Field`] error or a typed aggregate/candidate projection refusal.
    pub fn get_with_budget<T: Field>(
        self,
        key: &str,
        b: &ProjectionBudget,
    ) -> Result<T, ViewError> {
        b.nodes(1)?;
        b.bytes(key.len())?;
        self.value
            .with_binary_map_value_budgeted(key.as_bytes(), &b.lookups, |v| T::read(v, b))?
            .unwrap_or_else(T::missing)
    }

    /// Decode one compile-time atom-keyed assign using this payload's phase budget.
    ///
    /// # Errors
    /// Returns the selected [`Field`] error or a typed aggregate/candidate projection refusal.
    pub fn assign<T: Field>(self, key: &'static str) -> Result<T, ViewError> {
        self.assign_with_budget(key, self.budget)
    }

    /// Decode one compile-time atom-keyed assign under an explicit [`ProjectionBudget`].
    ///
    /// # Errors
    /// Returns the selected [`Field`] error or a typed aggregate/candidate projection refusal.
    pub fn assign_with_budget<T: Field>(
        self,
        key: &'static str,
        b: &ProjectionBudget,
    ) -> Result<T, ViewError> {
        b.nodes(1)?;
        let key_atom = Atom::try_from(key).map_err(|_| ViewError::InvalidField)?;
        self.value
            .with_atom_map_value_budgeted(&key_atom, &b.lookups, |v| T::read(v, b))?
            .unwrap_or_else(T::missing)
    }

    pub(crate) fn changed(self, key: &'static str) -> Result<bool, ViewError> {
        self.tracked_change(key)
            .map(|changed| changed.unwrap_or(true))
    }

    fn tracked_change(self, key: &'static str) -> Result<Option<bool>, ViewError> {
        let b = self.budget;
        b.nodes(1)?;
        self.value
            .with_atom_map_value_budgeted(&atom("__changed__"), &b.lookups, |changes| {
                if changes.as_atom()?.is_some_and(|a| a.as_str() == "nil") {
                    return Ok(None);
                }
                if !changes.is_map()? {
                    return Err(ViewError::InvalidField);
                }
                b.nodes(1)?;
                changes
                    .with_atom_map_value_budgeted(&atom(key), &b.lookups, |_| true)
                    .map(|v| Some(v.is_some()))
            })?
            .unwrap_or(Ok(None))
    }

    pub(crate) fn stream_field_changed(self, name: &'static str) -> Result<bool, ViewError> {
        let b = self.budget;
        match self.tracked_change("streams")? {
            None => return Ok(true),
            Some(false) => return Ok(false),
            Some(true) => {}
        }
        b.nodes(4)?;
        let name_atom = atom(name);
        self.value
            .with_atom_map_value_budgeted(&atom("streams"), &b.lookups, |streams| {
                streams
                    .with_atom_map_value_budgeted(&atom("__changed__"), &b.lookups, |changed| {
                        changed
                            .with_atom_map_value_budgeted(&atom("map"), &b.lookups, |inner| {
                                inner
                                    .with_atom_map_value_budgeted(&name_atom, &b.lookups, |_| true)
                                    .map(|v| v.unwrap_or(false))
                            })?
                            .unwrap_or(Ok(false))
                    })?
                    .unwrap_or(Ok(false))
            })?
            .unwrap_or(Ok(false))
    }

    pub(crate) fn connected_flag(self) -> Result<Option<bool>, ViewError> {
        self.value
            .with_atom_map_value_budgeted(
                &atom("__dreamvm_connected__"),
                &self.budget.lookups,
                |v| match v.as_atom()?.as_ref().map(|a| a.as_str()) {
                    Some("true") => Ok(Some(true)),
                    Some("false") => Ok(Some(false)),
                    _ => Ok(None),
                },
            )?
            .unwrap_or(Ok(None))
    }
}

/// Typed socket assigns. Derive for named records; socket state remains in BEAM.
pub trait Assigns: Field + 'static {
    /// Decode declared top-level fields while borrowing the original socket map.
    ///
    /// # Errors
    /// Returns [`ViewError::UnknownEvent`] for an unknown event tag, or a bounded field/shape/source error.
    fn decode(payload: Payload<'_>, budget: &ProjectionBudget) -> Result<Self, ViewError>;

    /// Encode explicit fields. Optional removal always writes the nil atom.
    ///
    /// Manual implementations must charge `budget.nodes(1)` for each emitted
    /// field's key metadata and encode its value via [`Field::write`], matching
    /// the derived implementation.
    ///
    /// # Errors
    /// Returns an output field or admission error before publication.
    fn fields(&self, budget: &ProjectionBudget) -> Result<Vec<(&'static str, Value)>, ViewError>;
}

/// Typed client event names and bounded string-keyed payload fields.
/// The derive also implements [`Field`] for ordinary tagged server messages.
pub trait LiveEvent: Field {
    /// Decode a client event; unknown tags are distinct from malformed payloads.
    ///
    /// # Errors
    /// Returns [`ViewError::UnknownEvent`] for an unknown event tag, or a bounded field/shape/source error.
    fn decode(
        name: &str,
        payload: Payload<'_>,
        budget: &ProjectionBudget,
    ) -> Result<Self, ViewError>;
}

/// Common authoring imports.
pub mod prelude {
    pub use crate::{
        Assigns, AttributeHref, AttributeNumber, AttributeText, Component, ComponentAssigns,
        Dynamic, EventOutcome, ExternalUrl, Field, FlashOp, HostAssign, Href, InternalRoute,
        KeyedRows, Limits, LiveEvent, LiveStream, LiveView, LiveViewError, MountCtx, Never,
        NoEvent, NoInfo, Payload, ProjectionBudget, RowKey, StreamInsert, StreamKey, StreamRow,
        SvgNumber, SvgPath, Template, Translate, Value, ViewBox, ViewCtx, ViewEffects, ViewError,
        ViewReady, ViewStep, heex, heex_svg, register_live_view,
    };
}

/// Publish immutable compiled callbacks; this table retains no view state.
#[macro_export]
macro_rules! register_live_view {
    ($view:ty) => {
        $crate::inventory::submit! { $crate::__private::Registration::of::<$view>() }
        $crate::__register_view_name!($view);
    };
}

/// Tells `dreamvm dev` which names the host executable already serves.
#[cfg(not(dreamvm_dev_reload))]
#[doc(hidden)]
#[macro_export]
macro_rules! __register_view_name {
    ($view:ty) => {
        $crate::inventory::submit! {
            $crate::__private::HostStaticLiveViewName {
                name: <$view as $crate::LiveView>::NAME,
            }
        }
    };
}

/// Tells the host which names this hot-reloaded crate serves.
#[cfg(dreamvm_dev_reload)]
#[doc(hidden)]
#[macro_export]
macro_rules! __register_view_name {
    ($view:ty) => {
        $crate::inventory::submit! {
            $crate::__private::DevLiveViewSpec {
                name: <$view as $crate::LiveView>::NAME,
                fingerprint: || <$view as $crate::LiveView>::template().fingerprint(),
            }
        }
    };
}

#[doc(hidden)]
pub mod __private {
    pub use crate::dispatch::Registration;
    pub use crate::field::{
        enum_field, enum_record, enum_tag, enum_unit, read_atom_field, read_named_field,
        write_named_field,
    };
    pub use crate::html::presence;
    pub use crate::html::{
        attribute_boolean, attribute_href, attribute_number, attribute_route, attribute_svg_path,
        attribute_text, attribute_translate, attribute_view_box,
    };
    pub use crate::render::{
        ContentContext, Slot, StreamKey, StreamRows, StreamSlot, project_slot, render_content,
        render_text, stream_slot,
    };
    pub use dreamvm::__private::core_bif::dev_abi::{DevLiveViewSpec, HostStaticLiveViewName};
}

/// Shipped Elixir companion source and precompiled `.beam` modules for
/// `DreamVM.LiveView` and `DreamVM.LiveView.Adapter`.
pub mod adapter {
    /// Generic companion source defining `DreamVM.LiveView` and `DreamVM.LiveView.Adapter`.
    pub const ADAPTER_EX: &str = include_str!("../sources/dreamvm_liveview_adapter.ex");
    /// Normalized `DreamVM.LiveView` macro module bytecode compiled with the pinned toolchain.
    pub const LIVEVIEW_BEAM: &[u8] = include_bytes!("../fixtures/Elixir.DreamVM.LiveView.beam");
    /// Canonical module name for the `use DreamVM.LiveView` macro module.
    pub const LIVEVIEW_MODULE: &str = "Elixir.DreamVM.LiveView";
    /// Normalized companion adapter bytecode compiled with the pinned toolchain.
    pub const ADAPTER_BEAM: &[u8] =
        include_bytes!("../fixtures/Elixir.DreamVM.LiveView.Adapter.beam");
    /// Generic companion adapter module name.
    pub const ADAPTER_MODULE: &str = "Elixir.DreamVM.LiveView.Adapter";
}

// ============================================================================
// Internal Zero-Unsafe `TurnRead` / `HAMT` Projection Helpers
// ============================================================================

#[inline]
fn lookup_atom_existing(atoms: &AtomTable, name: &str) -> Option<u32> {
    atoms.lookup(name)
}

#[inline(always)]
fn object_tail_checked<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    overflow: &'a [RawWord],
    raw: RawWord,
    expected_ptr_tag: u64,
) -> Result<Option<&'a [RawWord]>, ViewError> {
    let tag = raw.0 & TAG_MASK;
    if tag == expected_ptr_tag {
        read.space_slice(raw.0)
            .get((raw.0 >> 5) as usize..)
            .map(Some)
            .ok_or(ViewError::ProjectionRefused)
    } else if let Some((orig_tag, idx)) = raw.as_overflow_ref() {
        core::hint::cold_path();
        if orig_tag == expected_ptr_tag {
            overflow
                .get(idx..)
                .map(Some)
                .ok_or(ViewError::ProjectionRefused)
        } else {
            Ok(None)
        }
    } else {
        Ok(None)
    }
}

fn lend_heap_bin_window<R>(
    words: &[RawWord],
    total: usize,
    start: usize,
    end: usize,
    read_fn: impl FnOnce(&[u8]) -> R,
) -> Result<R, ViewError> {
    if total <= ON_HEAP_BIN_LIMIT {
        let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
        for (dst_chunk, w) in buf.as_chunks_mut::<8>().0.iter_mut().zip(words.iter()) {
            *dst_chunk = w.0.to_le_bytes();
        }
        let window = buf.get(start..end).ok_or(ViewError::ProjectionRefused)?;
        Ok(read_fn(window))
    } else {
        let byte_len = end.checked_sub(start).ok_or(ViewError::ProjectionRefused)?;
        let mut out = Vec::new();
        out.try_reserve(byte_len)
            .map_err(|_| ViewError::AllocationRefused)?;
        for i in start..end {
            let w = words
                .get(i / 8)
                .ok_or(ViewError::ProjectionRefused)?
                .0
                .to_le_bytes();
            out.push(w[i % 8]);
        }
        Ok(read_fn(&out))
    }
}

enum ResolvedRootBin<'a> {
    Slice(&'a [u8]),
    HeapWords { words: &'a [RawWord], total: usize },
}

impl ResolvedRootBin<'_> {
    #[inline(always)]
    fn byte_at(&self, index: usize) -> Option<u8> {
        match *self {
            Self::Slice(slice) => slice.get(index).copied(),
            Self::HeapWords { words, total } => {
                if index >= total {
                    return None;
                }
                words
                    .get(index >> 3)
                    .map(|w| (w.0 >> ((index & 7) * 8)) as u8)
            }
        }
    }
}

fn resolve_root_bin<'a>(
    read: &TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    bins: &'a OffHeapBinTable,
    orig: RawWord,
    needed_bits: usize,
) -> Result<ResolvedRootBin<'a>, ViewError> {
    let orig_tail = object_tail_checked(read, overflow, orig, TAG_BOXED)?
        .ok_or(ViewError::ProjectionRefused)?;
    let orig_hdr = orig_tail.first().ok_or(ViewError::ProjectionRefused)?.0;
    let orig_total = match orig_hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => RawWord::header_payload(orig_hdr),
        _ => return Err(ViewError::ProjectionRefused),
    };
    let orig_bits = orig_total
        .checked_mul(8)
        .ok_or(ViewError::ProjectionRefused)?;
    if needed_bits > orig_bits {
        return Err(ViewError::ProjectionRefused);
    }
    match orig_hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let bin_id = orig_tail.get(1).ok_or(ViewError::ProjectionRefused)?.0 as u32;
            let full = bins
                .get_slice(bin_id, orig_total)
                .ok_or(ViewError::ProjectionRefused)?;
            Ok(ResolvedRootBin::Slice(full))
        }
        HDR_HEAP_BIN => {
            let data_words = orig_total.div_ceil(8);
            let words = orig_tail
                .get(1..1 + data_words)
                .ok_or(ViewError::ProjectionRefused)?;
            Ok(ResolvedRootBin::HeapWords {
                words,
                total: orig_total,
            })
        }
        _ => Err(ViewError::ProjectionRefused),
    }
}

/// Compare a BEAM map key against `needle` without allocating when lengths differ.
fn binary_key_eq<'a>(
    read: &TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    bins: &'a OffHeapBinTable,
    raw: RawWord,
    needle: &[u8],
) -> Result<bool, ViewError> {
    let Some(tail) = object_tail_checked(read, overflow, raw, TAG_BOXED)? else {
        return Ok(false);
    };
    let hdr = tail.first().ok_or(ViewError::ProjectionRefused)?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let total = RawWord::header_payload(hdr);
            if total != needle.len() {
                return Ok(false);
            }
            let data_words = total.div_ceil(8);
            let words = tail
                .get(1..1 + data_words)
                .ok_or(ViewError::ProjectionRefused)?;
            lend_heap_bin_window(words, total, 0, total, |s| s == needle)
        }
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            if total != needle.len() {
                return Ok(false);
            }
            let bin_id = tail.get(1).ok_or(ViewError::ProjectionRefused)?.0 as u32;
            let slice = bins
                .get_slice(bin_id, total)
                .ok_or(ViewError::ProjectionRefused)?;
            Ok(slice == needle)
        }
        HDR_SUB_BIN => {
            let sub = tail.get(..4).ok_or(ViewError::ProjectionRefused)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 || sub[3].0 as usize != needle.len() {
                return Ok(false);
            }
            let byte_off = sub[2].0 as usize;
            let byte_len = needle.len();
            let needed_bits = byte_off
                .checked_mul(8)
                .and_then(|b| b.checked_add(usize::from(bit_off_rem)))
                .and_then(|b| b.checked_add(byte_len.checked_mul(8)?))
                .ok_or(ViewError::ProjectionRefused)?;
            let root = resolve_root_bin(read, overflow, bins, sub[1], needed_bits)?;
            if bit_off_rem == 0 {
                let end = byte_off + byte_len;
                match root {
                    ResolvedRootBin::Slice(full) => {
                        let window = full
                            .get(byte_off..end)
                            .ok_or(ViewError::ProjectionRefused)?;
                        Ok(window == needle)
                    }
                    ResolvedRootBin::HeapWords { words, total } => {
                        lend_heap_bin_window(words, total, byte_off, end, |s| s == needle)
                    }
                }
            } else {
                if needle.is_empty() {
                    return Ok(true);
                }
                let shift = bit_off_rem;
                let rshift = 8 - shift;
                let mut prev = root.byte_at(byte_off).ok_or(ViewError::ProjectionRefused)?;
                for (i, &expected) in needle.iter().enumerate() {
                    let next = root
                        .byte_at(byte_off + i + 1)
                        .ok_or(ViewError::ProjectionRefused)?;
                    let actual = (prev << shift) | (next >> rshift);
                    if actual != expected {
                        return Ok(false);
                    }
                    prev = next;
                }
                Ok(true)
            }
        }
        _ => Ok(false),
    }
}

fn hamt_lookup_atom_budgeted<'a>(
    read: &TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    mut node: RawWord,
    target_key: RawWord,
    work: &MapLookupBudget,
) -> Result<Option<RawWord>, ViewError> {
    use dreamvm::__private::core_heap::hamt::{HamtNodeView, decode_hamt_node};

    let Some(hash) = immediate_key_hash(target_key) else {
        return Ok(None);
    };
    let mut shift = 0u32;
    loop {
        let tail = object_tail_checked(read, overflow, node, TAG_BOXED)?
            .ok_or(ViewError::ProjectionRefused)?;
        match decode_hamt_node(tail).ok_or(ViewError::ProjectionRefused)? {
            HamtNodeView::Collision {
                pair_cnt,
                inline_kvs,
            } => {
                work.admit(pair_cnt)?;
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k_w, v_w] in pairs {
                    if k_w == target_key {
                        return Ok(Some(v_w));
                    }
                }
                return Ok(None);
            }
            HamtNodeView::Champ {
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
                ..
            } => {
                // 13 five-bit levels (shift = 0, 5, ..., 60) consume all 64 hash bits;
                // only a `Collision` node is valid once `shift >= 65`.
                if shift >= 65 {
                    return Err(ViewError::ProjectionRefused);
                }
                let bit = 1u32 << ((hash >> shift) & 31);
                if (datamap & bit) != 0 {
                    work.admit(1)?;
                    let slot = (datamap & (bit - 1)).count_ones() as usize;
                    let pair = inline_kvs
                        .get(2 * slot..2 * slot + 2)
                        .ok_or(ViewError::ProjectionRefused)?;
                    return Ok((pair[0] == target_key).then_some(pair[1]));
                }
                if (nodemap & bit) == 0 {
                    work.admit(0)?;
                    return Ok(None);
                }
                let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
                node = *subnodes
                    .get(node_slot)
                    .ok_or(ViewError::ProjectionRefused)?;
                shift += 5;
            }
        }
    }
}

fn hamt_lookup_binary_budgeted<'a>(
    read: &TurnRead<'a, 'a>,
    overflow: &'a [RawWord],
    bins: &'a OffHeapBinTable,
    mut node: RawWord,
    needle: &[u8],
    work: &MapLookupBudget,
) -> Result<Option<RawWord>, ViewError> {
    use dreamvm::__private::core_heap::hamt::{HamtNodeView, decode_hamt_node};

    let hash = binary_key_hash(needle);
    let mut shift = 0u32;
    loop {
        let tail = object_tail_checked(read, overflow, node, TAG_BOXED)?
            .ok_or(ViewError::ProjectionRefused)?;
        match decode_hamt_node(tail).ok_or(ViewError::ProjectionRefused)? {
            HamtNodeView::Collision {
                pair_cnt,
                inline_kvs,
            } => {
                work.admit(pair_cnt)?;
                let (pairs, _) = inline_kvs.as_chunks::<2>();
                for &[k_w, v_w] in pairs {
                    if binary_key_eq(read, overflow, bins, k_w, needle)? {
                        return Ok(Some(v_w));
                    }
                }
                return Ok(None);
            }
            HamtNodeView::Champ {
                datamap,
                nodemap,
                inline_kvs,
                subnodes,
                ..
            } => {
                // 13 five-bit levels (shift = 0, 5, ..., 60) consume all 64 hash bits;
                // only a `Collision` node is valid once `shift >= 65`.
                if shift >= 65 {
                    return Err(ViewError::ProjectionRefused);
                }
                let bit = 1u32 << ((hash >> shift) & 31);
                if (datamap & bit) != 0 {
                    work.admit(1)?;
                    let slot = (datamap & (bit - 1)).count_ones() as usize;
                    let pair = inline_kvs
                        .get(2 * slot..2 * slot + 2)
                        .ok_or(ViewError::ProjectionRefused)?;
                    return Ok(if binary_key_eq(read, overflow, bins, pair[0], needle)? {
                        Some(pair[1])
                    } else {
                        None
                    });
                }
                if (nodemap & bit) == 0 {
                    work.admit(0)?;
                    return Ok(None);
                }
                let node_slot = (nodemap & (bit - 1)).count_ones() as usize;
                node = *subnodes
                    .get(node_slot)
                    .ok_or(ViewError::ProjectionRefused)?;
                shift += 5;
            }
        }
    }
}

/// Compiles the Rust snippets in the Phoenix LiveView guide.
///
/// The page becomes one item whose documentation is the page, so rustdoc runs
/// every `rust` block as a doctest. Filter it with
/// `cargo test -p dreamvm-liveview --doc doc_pages`.
#[cfg(doctest)]
mod doc_pages {
    #[doc = include_str!("../../../docs/guides/phoenix-liveview.md")]
    pub struct GuidePhoenixLiveView;
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use dreamvm::__private::core_bif::RegionOwnerBifExt;
    use dreamvm::__private::core_heap::RegionOwner;
    use dreamvm::__private::core_heap::flatmap::alloc_flatmap_pairs_raw;
    use dreamvm::__private::core_heap::hamt::{
        HamtNodeView, champ_header, champ_meta_word, decode_hamt_node,
    };
    use dreamvm::__private::core_word::{SPACE_YOUNG, TAG_BOXED};

    #[test]
    fn full_render_includes_streams_with_an_empty_change_set() {
        let atoms = AtomTable::with_bootstrap();
        let atom_word = |name| RawWord::atom(atoms.intern(name));
        let changed = atom_word("__changed__");
        let mut owner = RegionOwner::with_capacity(128, 16);
        let (raw, overflow) = owner
            .with_bif_ctx(|ctx| {
                let empty = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
                let set =
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[(atom_word("map"), empty)]).unwrap();
                let streams = alloc_flatmap_pairs_raw(&mut ctx.heap, &[(changed, set)]).unwrap();
                let mut fields = [(changed, atom_word("nil")), (atom_word("streams"), streams)];
                fields.sort_unstable_by_key(|(key, _)| key.0);
                alloc_flatmap_pairs_raw(&mut ctx.heap, &fields).unwrap()
            })
            .unwrap();
        let b = ProjectionBudget::default();
        let value = MapValueRef {
            spaces: [&owner.young[..owner.young_top], &[], &[], &[]],
            overflow: overflow
                .as_ref()
                .map_or(&[], |scratch| scratch.words.as_slice()),
            bins: &owner.bins,
            atoms: &atoms,
            raw,
        };
        assert_eq!(
            Payload { value, budget: &b }.stream_field_changed("items"),
            Ok(true)
        );
    }

    #[test]
    fn hamt_lookup_rejects_excessive_depth_instead_of_returning_none() {
        let atoms = AtomTable::with_bootstrap();
        let target_atom = RawWord::atom(atoms.intern("loop_key"));
        let atom_hash = immediate_key_hash(target_atom).expect("atom hash");
        let bin_hash = binary_key_hash(b"loop_key");

        // Build a 15-level Champ chain (shift reaches 75 > 65) matching `decode_hamt_node`.
        let build_deep_hamt = |hash: u64| -> (Vec<RawWord>, RawWord) {
            let mut heap = Vec::new();
            let depth = 15usize;
            for level in 0..depth {
                let shift = (level as u32) * 5;
                let bit = 1u32 << (hash.unbounded_shr(shift) & 31);
                let next_idx = if level + 1 < depth {
                    (level + 1) * 3
                } else {
                    level * 3
                };
                let next_ptr =
                    RawWord(((next_idx as u64) << 5) | ((SPACE_YOUNG as u64) << 3) | TAG_BOXED);
                heap.push(champ_header(false, 0, bit));
                heap.push(champ_meta_word(bit));
                heap.push(next_ptr);
            }
            let root = RawWord(((SPACE_YOUNG as u64) << 3) | TAG_BOXED);
            (heap, root)
        };

        let bins = OffHeapBinTable::new();
        let work = MapLookupBudget::new(4096, 262_144);

        let (atom_heap, atom_root) = build_deep_hamt(atom_hash);
        assert!(matches!(
            decode_hamt_node(&atom_heap[0..3]),
            Some(HamtNodeView::Champ { datamap: 0, .. })
        ));
        let read_atom = TurnRead::new([&atom_heap, &[], &[], &[]], &bins);
        assert_eq!(
            hamt_lookup_atom_budgeted(&read_atom, &[], atom_root, target_atom, &work),
            Err(ViewError::ProjectionRefused)
        );

        let (bin_heap, bin_root) = build_deep_hamt(bin_hash);
        let read_bin = TurnRead::new([&bin_heap, &[], &[], &[]], &bins);
        assert_eq!(
            hamt_lookup_binary_budgeted(&read_bin, &[], &bins, bin_root, b"loop_key", &work),
            Err(ViewError::ProjectionRefused)
        );
    }

    #[test]
    fn hamt_lookup_rejects_champ_node_at_shift_65_even_with_empty_bitmaps() {
        let atoms = AtomTable::with_bootstrap();
        let target_atom = RawWord::atom(atoms.intern("shift65_key"));
        let atom_hash = immediate_key_hash(target_atom).expect("atom hash");
        let bin_hash = binary_key_hash(b"shift65_key");

        // 13 valid Champ levels (shift = 0, 5, ..., 60) pointing to a 14th Champ node
        // at shift = 65 whose datamap and nodemap are both 0. Because all 64 hash bits
        // are already exhausted at shift = 65, a Champ node there is malformed and must
        // return `ProjectionRefused`, never `Ok(None)`.
        let build_shift65_champ = |hash: u64| -> (Vec<RawWord>, RawWord) {
            let mut heap = Vec::new();
            for level in 0..13usize {
                let shift = (level as u32) * 5;
                let bit = 1u32 << ((hash >> shift) & 31);
                let next_idx = (level + 1) * 3;
                let next_ptr =
                    RawWord(((next_idx as u64) << 5) | ((SPACE_YOUNG as u64) << 3) | TAG_BOXED);
                heap.push(champ_header(false, 0, bit));
                heap.push(champ_meta_word(bit));
                heap.push(next_ptr);
            }
            // Level 13 (shift == 65): malformed empty Champ node (2 words).
            heap.push(champ_header(false, 0, 0));
            heap.push(champ_meta_word(0));
            let root = RawWord(((SPACE_YOUNG as u64) << 3) | TAG_BOXED);
            (heap, root)
        };

        let bins = OffHeapBinTable::new();
        let work = MapLookupBudget::new(4096, 262_144);

        let (atom_heap, atom_root) = build_shift65_champ(atom_hash);
        let read_atom = TurnRead::new([&atom_heap, &[], &[], &[]], &bins);
        assert_eq!(
            hamt_lookup_atom_budgeted(&read_atom, &[], atom_root, target_atom, &work),
            Err(ViewError::ProjectionRefused)
        );

        let (bin_heap, bin_root) = build_shift65_champ(bin_hash);
        let read_bin = TurnRead::new([&bin_heap, &[], &[], &[]], &bins);
        assert_eq!(
            hamt_lookup_binary_budgeted(&read_bin, &[], &bins, bin_root, b"shift65_key", &work),
            Err(ViewError::ProjectionRefused)
        );
    }

    #[test]
    fn template_render_rejects_mismatched_statics_and_slots() {
        #[derive(crate::Assigns)]
        struct Empty {
            x: i64,
        }
        let malformed = Template::<Empty> {
            context: crate::render::ContentContext::Html,
            statics: &["<a>", "</a>"],
            fingerprint: 1,
            root: false,
            stream_id_slot: None,
            slots: &[],
        };
        assert_eq!(
            malformed.render_html(&Empty { x: 1 }, &ProjectionBudget::default()),
            Err(ViewError::InvalidContext)
        );
    }
}
