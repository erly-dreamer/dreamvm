#![forbid(unsafe_code)]

//! Read detached BEAM terms inside [`OwnedTerm::with_view`](crate::OwnedTerm::with_view).

use std::borrow::Cow;

use dreamvm_core_heap::bigint::{BigIntView, read_bigint_view};
use dreamvm_core_heap::binary::BinBytes;
use dreamvm_core_heap::cold_resources::ColdKind;
use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN,
    HDR_SUBTAG_MASK, HeaderWord, TAG_BOXED,
};

use crate::core_codec::checked_map_pairs;
use crate::{BeamDecode, CoreDecodeError, TurnDecoder};

/// Shape of a detached BEAM value. The atom `nil` has kind [`Self::Atom`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermKind {
    /// An atom.
    Atom,
    /// An integer of any magnitude.
    Integer,
    /// A floating-point number.
    Float,
    /// A whole number of bytes.
    Binary,
    /// A bitstring whose length is not a whole number of bytes.
    Bitstring,
    /// The empty list `[]`.
    EmptyList,
    /// A nonempty proper list.
    List,
    /// A list with a tail other than `[]`.
    ImproperList,
    /// A tuple.
    Tuple,
    /// A map.
    Map,
    /// A process identifier.
    Pid,
    /// A port identifier.
    Port,
    /// A reference.
    Ref,
    /// A Rust resource.
    Resource,
    /// A function.
    Fun,
    /// A native record.
    Record,
    /// An unrecognized term.
    Other,
}

/// Read-only access to the root and children of one detached term.
pub struct TermCursor<'a, 'call> {
    decoder: &'a TurnDecoder<'a, 'call>,
    root: BrandWord<'call>,
}

impl<'a, 'call> TermCursor<'a, 'call> {
    pub(crate) fn new(decoder: &'a TurnDecoder<'a, 'call>, root: BrandWord<'call>) -> Self {
        Self { decoder, root }
    }

    /// The word at the root of the detached term.
    #[must_use]
    pub const fn root(&self) -> BrandWord<'call> {
        self.root
    }

    /// Read the root or any child as a typed Rust value.
    ///
    /// # Errors
    ///
    /// Returns a decode error if the word does not match the requested type.
    pub fn decode<T: BeamDecode<'a>>(&self, word: BrandWord<'call>) -> Result<T, CoreDecodeError> {
        self.decoder.decode(word)
    }

    /// Inspect a root or child word. Pass words from its tuple, list or map
    /// back to the same cursor to inspect deeper levels.
    #[must_use]
    pub fn view(&self, word: BrandWord<'call>) -> TermView<'a, 'call> {
        let read = self.decoder.read();
        if let Some(value) = word.as_small() {
            return TermView::Small(value);
        }
        let raw = word.raw();
        if let Some(id) = raw.as_atom() {
            return TermView::Atom(AtomView {
                id,
                atoms: self.decoder.atoms(),
            });
        }
        if raw.is_nil() {
            return TermView::EmptyList;
        }
        if let Some((head, tail)) = read.as_cons(word) {
            return TermView::Cons { head, tail };
        }
        if let Some(len) = read.tuple_arity(word) {
            return TermView::Tuple(TupleView {
                decoder: self.decoder,
                word,
                len,
            });
        }
        if let Some(float) = read.as_float(word) {
            return TermView::Float(float);
        }
        if let Some(big) = read_bigint_view(read, word) {
            return TermView::Big(big);
        }
        if let Some(bytes) = BinBytes::in_turn(read, word) {
            return TermView::Bytes(BytesView::new(bytes));
        }
        TermView::Opaque(self.opaque_kind(word))
    }

    /// Classify a root or child. Classifying a nonempty list scans its spine
    /// to distinguish proper and improper lists.
    #[must_use]
    pub fn kind(&self, word: BrandWord<'call>) -> TermKind {
        match self.view(word) {
            TermView::Small(_) | TermView::Big(_) => TermKind::Integer,
            TermView::Float(_) => TermKind::Float,
            TermView::Atom(_) => TermKind::Atom,
            TermView::Bytes(_) => TermKind::Binary,
            TermView::Tuple(_) => TermKind::Tuple,
            TermView::EmptyList => TermKind::EmptyList,
            TermView::Opaque(kind) => kind,
            TermView::Cons { mut tail, .. } => {
                while let Some((_, rest)) = self.decoder.read().as_cons(tail) {
                    tail = rest;
                }
                if tail.raw().is_nil() {
                    TermKind::List
                } else {
                    TermKind::ImproperList
                }
            }
        }
    }

    /// Read the key and value words of a map. The pairs are collected in a
    /// temporary vector and have unspecified order.
    ///
    /// # Errors
    ///
    /// Returns a decode error if the word is not a readable map.
    pub fn map_entries(
        &self,
        word: BrandWord<'call>,
    ) -> Result<impl Iterator<Item = (BrandWord<'call>, BrandWord<'call>)>, CoreDecodeError> {
        self.decoder.ensure_map(word)?;
        let read = self.decoder.read();
        Ok(checked_map_pairs(read, word.raw())?
            .into_iter()
            .map(|(key, value)| (read.brand(key), read.brand(value))))
    }

    fn opaque_kind(&self, word: BrandWord<'call>) -> TermKind {
        let raw = word.raw();
        if raw.as_pid().is_some() {
            return TermKind::Pid;
        }
        if raw.as_port().is_some() {
            return TermKind::Port;
        }
        let read = self.decoder.read();
        let Some([hdr, ..]) = read.object_slice(raw, TAG_BOXED) else {
            return TermKind::Other;
        };
        match hdr.0 & HDR_SUBTAG_MASK {
            HDR_FLATMAP | HDR_HAMT_NODE => TermKind::Map,
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => TermKind::Bitstring,
            HDR_NATIVE_REC => TermKind::Record,
            HDR_LOCAL_REF => TermKind::Ref,
            HDR_CLOSURE => TermKind::Fun,
            HDR_EXTERNAL_ID => match HeaderWord(hdr.0).flags() & 0b11 {
                0 => TermKind::Pid,
                1 => TermKind::Port,
                _ => TermKind::Ref,
            },
            HDR_COLD_HANDLE => match ColdKind::from_u8(HeaderWord(hdr.0).flags()) {
                Some(ColdKind::Resource) => TermKind::Resource,
                Some(ColdKind::NativeCallable) => TermKind::Fun,
                Some(ColdKind::MagicRef) => TermKind::Ref,
                None => TermKind::Other,
            },
            _ => TermKind::Other,
        }
    }
}

/// A detached word interpreted in the cursor's read scope.
pub enum TermView<'a, 'call> {
    /// An atom.
    Atom(AtomView<'a>),
    /// An immediate integer.
    Small(i64),
    /// A boxed integer.
    Big(BigIntView<'a>),
    /// A float.
    Float(f64),
    /// A binary, possibly packed inline or shifted.
    Bytes(BytesView<'a>),
    /// A tuple with indexed child access.
    Tuple(TupleView<'a, 'call>),
    /// The empty list.
    EmptyList,
    /// A list cell. Inspect the tail to distinguish proper from improper lists.
    Cons {
        /// The first element.
        head: BrandWord<'call>,
        /// The remaining list or its final tail.
        tail: BrandWord<'call>,
    },
    /// A term whose shape is known. Access maps with [`TermCursor::map_entries`].
    Opaque(TermKind),
}

/// An atom in the detached term's atom table.
pub struct AtomView<'a> {
    id: u32,
    atoms: &'a AtomTable,
}

impl AtomView<'_> {
    /// Resolve the atom name.
    #[must_use]
    pub fn resolve(&self) -> Option<String> {
        self.atoms.resolve(self.id)
    }

    /// Compare the atom with a name without copying it.
    #[must_use]
    pub fn is_str(&self, expected: &str) -> bool {
        self.atoms.with_str(self.id, |name| name == expected) == Some(true)
    }
}

/// A detached tuple. Indices start at zero.
pub struct TupleView<'a, 'call> {
    decoder: &'a TurnDecoder<'a, 'call>,
    word: BrandWord<'call>,
    len: usize,
}

impl<'call> TupleView<'_, 'call> {
    /// The number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether this is the empty tuple.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Look up a child word by zero-based index.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<BrandWord<'call>> {
        self.decoder
            .read()
            .tuple_element_1based(self.word, index.checked_add(1)?)
    }
}

/// Bytes of a detached binary. Indexing reads inline and shifted bytes in place.
pub struct BytesView<'a>(BinBytes<'a>);

impl<'a> BytesView<'a> {
    pub(crate) const fn new(bytes: BinBytes<'a>) -> Self {
        Self(bytes)
    }

    /// Byte length.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether this is the empty binary.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Read a byte at a zero-based index.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<u8> {
        self.0.get(index)
    }

    /// Borrow contiguous bytes or copy them from packed storage.
    #[must_use]
    pub fn into_cow(self) -> Cow<'a, [u8]> {
        match self.0.borrowed() {
            Some(bytes) => Cow::Borrowed(bytes),
            None => {
                let mut bytes = vec![0; self.len()];
                self.0.copy_to(&mut bytes);
                Cow::Owned(bytes)
            }
        }
    }
}
