//! Read a BEAM term in place, without first converting it to a Rust value.
//!
//! [`CoreBifEnv::view`] classifies a [`BifVal`] as a [`TermView`]. Each view borrows the
//! environment, so the compiler rejects allocating on the heap while one is in use. The
//! [`BifVal`]s a view hands out are plain `Copy` handles that stay valid until the native
//! function returns, including across allocations.
//!
//! [`AtomMapSchema`] names a fixed set of atom keys. Maps built from one schema share a
//! single keys tuple, so recognising such a map is one comparison.

use core::cell::OnceCell;
use core::fmt::Write as _;
use core::marker::PhantomData;

use dreamvm_core_heap::HeapMut;
use dreamvm_core_heap::bigint::{BigInt, BigIntView, view_bigint_in_heap};
use dreamvm_core_heap::binary::{BinBytes, BinView};
use dreamvm_core_heap::cold_resources::{ColdKind, read_cold_handle_in_heap};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_with_descriptor_raw, flatmap_entries_in_heap,
    flatmap_keys_word, flatmap_or_hamt_get_in_heap,
};
use dreamvm_core_heap::hamt::{HamtDfs, hamt_head_size, map_get_binary_in_turn};
use dreamvm_core_heap::literal_pool::{LiteralPool, PinnedDescriptor, PoolId};
use dreamvm_core_word::erly_bridge::resolve_erly_atom;
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, BOOTSTRAP_ATOMS, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE,
    HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, IMM_BYTE_MASK, IMM_PID_TAG,
    IMM_PORT_TAG, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_symbols::Atom;

use crate::registry::CoreBifEnv;
use crate::term_ops::admit_words;
use crate::{BIF_RAW, BifErr, BifVal};

type CallBrand<'call> = PhantomData<fn(&'call ()) -> &'call ()>;

/// A borrowed view of one BEAM term, from [`CoreBifEnv::view`].
///
/// The variants that carry a [`BifVal`] are opaque here; decode the value with
/// `env.decode::<Pid>(val)`, `env.decode::<Resource<T>>(val)` and so on.
pub enum TermView<'a, 'call> {
    /// An atom, including `true`, `false` and `nil`.
    Atom(AtomView<'a>),
    /// An integer of any size.
    Int(IntView<'a>),
    /// A float.
    Float(f64),
    /// A binary: a whole number of bytes.
    Bytes(BytesView<'a>),
    /// A bitstring whose length is not a whole number of bytes.
    Bitstring(BifVal<'call>),
    /// A tuple, including `{}`.
    Tuple(TupleView<'a, 'call>),
    /// A list, including `[]` and improper lists.
    List(ListView<'a, 'call>),
    /// A map of any size.
    Map(MapView<'a, 'call>),
    /// A process identifier.
    Pid(BifVal<'call>),
    /// A port identifier.
    Port(BifVal<'call>),
    /// A reference that is not a Rust resource.
    Ref(BifVal<'call>),
    /// A handle to a Rust resource.
    Resource(BifVal<'call>),
    /// A fun.
    Fun(BifVal<'call>),
    /// Any other term, such as a native record.
    Other(BifVal<'call>),
}

impl<'a, 'call> TermView<'a, 'call> {
    #[doc(hidden)]
    pub fn new(heap: &'a HeapMut<'call>, atoms: &'a AtomTable, val: BifVal<'call>) -> Self {
        let raw = val.raw(BIF_RAW);
        if let Some(int) = raw.as_small() {
            return Self::Int(IntView::Small(int));
        }
        if let Some(id) = raw.as_atom() {
            return Self::Atom(AtomView { id, atoms });
        }
        if raw.is_nil() || heap.object_tail(raw, TAG_CONS).is_some() {
            return Self::List(ListView { heap, list: val });
        }
        if raw == RawWord::EMPTY_TUPLE {
            return Self::Tuple(TupleView::new(&[]));
        }
        match raw.0 & IMM_BYTE_MASK {
            IMM_PID_TAG => return Self::Pid(val),
            IMM_PORT_TAG => return Self::Port(val),
            _ => {}
        }
        if let Some(tail) = heap.object_tail(raw, TAG_TUPLE) {
            return tuple_words(tail).map_or(Self::Other(val), |w| Self::Tuple(TupleView::new(w)));
        }
        Self::boxed(heap, atoms, val).unwrap_or(Self::Other(val))
    }

    fn boxed(heap: &'a HeapMut<'call>, atoms: &'a AtomTable, val: BifVal<'call>) -> Option<Self> {
        let raw = val.raw(BIF_RAW);
        let tail = heap.object_tail(raw, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        let map = |len| {
            Self::Map(MapView {
                heap,
                atoms,
                map: val,
                len,
            })
        };
        Some(match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => match BinBytes::in_heap(heap, raw) {
                Some(bytes) => Self::Bytes(BytesView {
                    bytes,
                    copied: OnceCell::new(),
                }),
                None => Self::Bitstring(val),
            },
            HDR_BIG_INT => Self::Int(IntView::Big(BigIntRef(view_bigint_in_heap(heap, raw)?))),
            HDR_FLOAT => Self::Float(f64::from_bits(tail.get(1)?.0)),
            HDR_FLATMAP => map(RawWord::header_payload(hdr)),
            HDR_HAMT_NODE => map(hamt_head_size(tail)?),
            HDR_LOCAL_REF => Self::Ref(val),
            HDR_CLOSURE => Self::Fun(val),
            HDR_EXTERNAL_ID => match (hdr >> 7) & 0b11 {
                0 => Self::Pid(val),
                1 => Self::Port(val),
                _ => Self::Ref(val),
            },
            HDR_COLD_HANDLE => match read_cold_handle_in_heap(heap, raw)?.kind {
                ColdKind::Resource => Self::Resource(val),
                ColdKind::MagicRef => Self::Ref(val),
                ColdKind::NativeCallable => Self::Fun(val),
            },
            _ => return None,
        })
    }
}

fn tuple_words(tail: &[RawWord]) -> Option<&[RawWord]> {
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    tail.get(1..1 + RawWord::header_payload(hdr))
}

/// An atom. No method runs caller code while the atom table is locked, so it is safe to
/// intern atoms from [`Self::with_copied_str`].
#[derive(Clone, Copy)]
pub struct AtomView<'a> {
    id: u32,
    atoms: &'a AtomTable,
}

impl AtomView<'_> {
    /// The atom as an owned [`Atom`].
    #[must_use]
    pub fn to_atom(&self) -> Option<Atom> {
        resolve_erly_atom(self.atoms, RawWord::atom(self.id)).ok()
    }

    /// The atom's name.
    #[must_use]
    pub fn resolve(&self) -> Option<String> {
        self.atoms.resolve(self.id)
    }

    /// The name without a copy or a lock, when this is one of the few atoms every VM
    /// defines at startup (`ok`, `error`, `true`, ...).
    #[must_use]
    pub fn as_static_str(&self) -> Option<&'static str> {
        let name = *BOOTSTRAP_ATOMS.get((self.id as usize).checked_sub(1)?)?;
        (self.atoms.frozen_base().get_str(self.id) == Some(name)).then_some(name)
    }

    /// Whether the atom's name is `expected`.
    #[must_use]
    pub fn is_str(&self, expected: &str) -> bool {
        self.atoms.with_str(self.id, |name| name == expected) == Some(true)
    }

    /// `true` and `false` as a Rust `bool`; `None` for any other atom.
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self.id {
            ATOM_TRUE => Some(true),
            ATOM_FALSE => Some(false),
            _ => None,
        }
    }

    /// Calls `f` with a copy of the name, made on the stack up to 128 bytes.
    pub fn with_copied_str<R>(&self, f: impl FnOnce(&str) -> R) -> Option<R> {
        enum Copied {
            Stack([u8; 128], usize),
            Heap(String),
        }
        let copied = self.atoms.with_str(self.id, |name| {
            let mut buf = [0u8; 128];
            match buf.get_mut(..name.len()) {
                Some(dst) => {
                    dst.copy_from_slice(name.as_bytes());
                    Copied::Stack(buf, name.len())
                }
                None => Copied::Heap(name.to_owned()),
            }
        })?;
        match &copied {
            Copied::Stack(buf, len) => core::str::from_utf8(&buf[..*len]).ok().map(f),
            Copied::Heap(name) => Some(f(name)),
        }
    }
}

/// An integer of any size.
#[derive(Clone, Copy)]
pub enum IntView<'a> {
    /// An integer stored in the term word itself (61 bits).
    Small(i64),
    /// A larger integer. Read it through the methods of [`IntView`].
    Big(BigIntRef<'a>),
}

/// The digits of an [`IntView::Big`].
#[derive(Clone, Copy)]
pub struct BigIntRef<'a>(BigIntView<'a>);

impl IntView<'_> {
    #[must_use]
    pub const fn is_negative(&self) -> bool {
        match self {
            Self::Small(v) => *v < 0,
            Self::Big(big) => big.0.is_negative,
        }
    }

    /// The number of 64-bit limbs in the magnitude; zero has none.
    #[must_use]
    pub fn limb_count(&self) -> usize {
        match self {
            Self::Small(v) => usize::from(*v != 0),
            Self::Big(big) => big.0.limb_count(),
        }
    }

    /// The magnitude's 64-bit limbs, least significant first.
    pub fn limbs(&self) -> impl ExactSizeIterator<Item = u64> {
        (0..self.limb_count()).map(|i| match self {
            Self::Small(v) => v.unsigned_abs(),
            Self::Big(big) => big.0.limb(i),
        })
    }

    #[must_use]
    pub fn to_bigint(&self) -> BigInt {
        match self {
            Self::Small(v) => BigInt::from(*v),
            Self::Big(big) => big.0.to_bigint(),
        }
    }

    /// The value, or `None` when it does not fit an `i64`.
    #[must_use]
    pub fn to_i64(&self) -> Option<i64> {
        match self {
            Self::Small(v) => Some(*v),
            Self::Big(_) => self.to_i128()?.try_into().ok(),
        }
    }

    /// The value, or `None` when it does not fit an `i128`.
    #[must_use]
    pub fn to_i128(&self) -> Option<i128> {
        if self.limb_count() > 2 {
            return None;
        }
        let magnitude = self
            .limbs()
            .enumerate()
            .fold(0u128, |acc, (i, limb)| acc | (u128::from(limb) << (64 * i)));
        if self.is_negative() {
            0i128.checked_sub_unsigned(magnitude)
        } else {
            magnitude.try_into().ok()
        }
    }

    /// Appends the value in base 10.
    pub fn write_decimal(&self, out: &mut String) {
        // Writing to a `String` cannot fail.
        let _ = match self {
            Self::Small(v) => write!(out, "{v}"),
            Self::Big(big) => write!(out, "{}", big.0.to_bigint()),
        };
    }
}

/// The bytes of a binary.
///
/// [`Self::get`] and [`Self::iter`] read any binary in place. [`Self::as_slice`] borrows a
/// binary stored off the process heap. A binary stored on the heap (64 bytes or fewer),
/// in a literal, or at a bit offset is copied once, on the stack up to 64 bytes.
pub struct BytesView<'a> {
    bytes: BinBytes<'a>,
    copied: OnceCell<BinView<'a>>,
}

impl<'a> BytesView<'a> {
    #[must_use]
    pub const fn len(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Whether [`Self::as_slice`] borrows the binary's own storage.
    #[must_use]
    pub fn is_zero_copy(&self) -> bool {
        self.bytes.borrowed().is_some()
    }

    /// The binary's own storage when [`Self::is_zero_copy`]. Unlike [`Self::as_slice`],
    /// the slice can outlive this view.
    #[must_use]
    pub fn borrowed(&self) -> Option<&'a [u8]> {
        self.bytes.borrowed()
    }

    /// Byte `idx`, or `None` past the end.
    #[must_use]
    pub fn get(&self, idx: usize) -> Option<u8> {
        self.bytes.get(idx)
    }

    /// The bytes one at a time.
    pub fn iter(&self) -> impl Iterator<Item = u8> {
        (0..self.len()).map_while(|idx| self.bytes.get(idx))
    }

    /// All the bytes as one slice.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        if let Some(bytes) = self.bytes.borrowed() {
            return bytes;
        }
        self.copied.get_or_init(|| self.read()).as_slice()
    }

    fn read(&self) -> BinView<'a> {
        self.bytes
            .read()
            .expect("the window was checked when the view was made")
    }

    /// The bytes as text.
    ///
    /// # Errors
    ///
    /// When the bytes are not UTF-8.
    pub fn as_str(&self) -> Result<&str, core::str::Utf8Error> {
        core::str::from_utf8(self.as_slice())
    }

    #[must_use]
    pub fn into_vec(mut self) -> Vec<u8> {
        self.copied.take().unwrap_or_else(|| self.read()).into_vec()
    }
}

macro_rules! term_slice_view {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy)]
        pub struct $name<'a, 'call> {
            words: &'a [RawWord],
            _brand: CallBrand<'call>,
        }

        impl<'a, 'call> $name<'a, 'call> {
            const fn new(words: &'a [RawWord]) -> Self {
                Self {
                    words,
                    _brand: PhantomData,
                }
            }

            #[must_use]
            pub const fn len(&self) -> usize {
                self.words.len()
            }

            #[must_use]
            pub const fn is_empty(&self) -> bool {
                self.words.is_empty()
            }

            /// The term at the zero-based `idx`.
            #[must_use]
            pub fn get(&self, idx: usize) -> Option<BifVal<'call>> {
                self.words
                    .get(idx)
                    .map(|&word| BifVal::from_raw_unchecked_call(BIF_RAW, word))
            }

            pub fn iter(&self) -> impl ExactSizeIterator<Item = BifVal<'call>> + use<'a, 'call> {
                self.words
                    .iter()
                    .map(|&word| BifVal::from_raw_unchecked_call(BIF_RAW, word))
            }
        }
    };
}

term_slice_view! {
    /// The elements of a tuple. Indexes start at zero, unlike `element/2`.
    TupleView
}

term_slice_view! {
    /// The values of a map that uses an [`AtomMapSchema`]'s keys tuple, in the order of
    /// [`AtomMapSchema::slot`].
    FlatMapValues
}

/// A list.
#[derive(Clone, Copy)]
pub struct ListView<'a, 'call> {
    heap: &'a HeapMut<'call>,
    list: BifVal<'call>,
}

impl<'a, 'call> ListView<'a, 'call> {
    /// Whether this is `[]`.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.raw(BIF_RAW).is_nil()
    }

    /// The head and tail, or `None` for `[]`.
    #[must_use]
    pub fn uncons(&self) -> Option<(BifVal<'call>, BifVal<'call>)> {
        self.iter().uncons()
    }

    /// The elements. An improper list ends at its tail, which [`ListIter::tail`] returns.
    #[must_use]
    pub const fn iter(&self) -> ListIter<'a, 'call> {
        ListIter {
            heap: self.heap,
            rest: self.list,
        }
    }

    /// The elements, or `None` for an improper list.
    #[must_use]
    pub fn to_vec(&self) -> Option<Vec<BifVal<'call>>> {
        let mut iter = self.iter();
        let elems = iter.by_ref().collect();
        iter.tail().raw(BIF_RAW).is_nil().then_some(elems)
    }
}

/// The elements of a [`ListView`].
#[derive(Clone)]
pub struct ListIter<'a, 'call> {
    heap: &'a HeapMut<'call>,
    rest: BifVal<'call>,
}

impl<'call> ListIter<'_, 'call> {
    /// What follows the elements yielded so far. After the last one this is `[]` for a
    /// proper list.
    #[must_use]
    pub const fn tail(&self) -> BifVal<'call> {
        self.rest
    }

    fn uncons(&self) -> Option<(BifVal<'call>, BifVal<'call>)> {
        let cell = self.heap.object_tail(self.rest.raw(BIF_RAW), TAG_CONS)?;
        let [head, tail] = *cell.first_chunk::<2>()?;
        Some((
            BifVal::from_raw_unchecked_call(BIF_RAW, head),
            BifVal::from_raw_unchecked_call(BIF_RAW, tail),
        ))
    }
}

impl<'call> Iterator for ListIter<'_, 'call> {
    type Item = BifVal<'call>;

    fn next(&mut self) -> Option<Self::Item> {
        let (head, tail) = self.uncons()?;
        self.rest = tail;
        Some(head)
    }
}

/// A map.
#[derive(Clone, Copy)]
pub struct MapView<'a, 'call> {
    heap: &'a HeapMut<'call>,
    atoms: &'a AtomTable,
    map: BifVal<'call>,
    len: usize,
}

impl<'a, 'call> MapView<'a, 'call> {
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The value under `key`. Keys compare with `=:=`, so `1` does not find `1.0`.
    #[must_use]
    pub fn get(&self, key: BifVal<'call>) -> Option<BifVal<'call>> {
        flatmap_or_hamt_get_in_heap(
            self.heap,
            Some(self.atoms),
            self.map.raw(BIF_RAW),
            key.raw(BIF_RAW),
        )
        .ok()
        .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
    }

    /// The value under the atom `name`. Creates no atom when there is none by that name.
    #[must_use]
    pub fn get_atom(&self, name: &str) -> Option<BifVal<'call>> {
        self.get(BifVal::atom(BIF_RAW, self.atoms.lookup(name)?))
    }

    /// The value under the binary key `key` (byte-exact match).
    #[must_use]
    pub fn get_binary(&self, key: &[u8]) -> Option<BifVal<'call>> {
        let read = self.heap.turn_read();
        map_get_binary_in_turn(&read, self.map.raw(BIF_RAW), key)
            .ok()
            .flatten()
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
    }

    /// The value under the binary key whose bytes are `key` (UTF-8).
    #[must_use]
    pub fn get_str(&self, key: &str) -> Option<BifVal<'call>> {
        self.get_binary(key.as_bytes())
    }

    /// Calls `f` with each key and value, in no particular order, until it returns an
    /// error.
    ///
    /// # Errors
    ///
    /// The error from `f`.
    pub fn try_for_each<E: From<BifErr>>(
        &self,
        mut f: impl FnMut(BifVal<'call>, BifVal<'call>) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut visit = |key, val| {
            f(
                BifVal::from_raw_unchecked_call(BIF_RAW, key),
                BifVal::from_raw_unchecked_call(BIF_RAW, val),
            )
        };
        let root = self.map.raw(BIF_RAW);
        if let Some((keys, vals)) = flatmap_entries_in_heap(self.heap, root) {
            return keys.iter().zip(vals).try_for_each(|(&k, &v)| visit(k, v));
        }
        let mut walk = HamtDfs::new(self.heap, &root);
        while let Some(pairs) = walk.next_pairs().map_err(BifErr::from_heap_err)? {
            for &[key, val] in pairs.as_chunks::<2>().0 {
                visit(key, val)?;
            }
        }
        Ok(())
    }

    /// The values, when this map uses `schema`'s own keys tuple. `None` says nothing about
    /// the map's keys: a map built elsewhere can hold the same keys in another tuple. See
    /// [`CoreBifEnv::extract_schema_values`].
    #[must_use]
    pub fn values_for_descriptor(
        &self,
        schema: &AtomMapSchema,
    ) -> Option<FlatMapValues<'a, 'call>> {
        if self.atoms.table_id() != schema.table_id
            || self.heap.effective_lit().pool_id() != Some(schema.pool_id)
        {
            return None;
        }
        descriptor_values(self.heap, self.map.raw(BIF_RAW), schema).map(FlatMapValues::new)
    }
}

fn descriptor_values<'h>(
    heap: &'h HeapMut<'_>,
    map: RawWord,
    schema: &AtomMapSchema,
) -> Option<&'h [RawWord]> {
    let (_, keys_word, _) = flatmap_keys_word(heap, map)?;
    if keys_word != schema.pinned.keys_word {
        return None;
    }
    flatmap_entries_in_heap(heap, map).map(|(_, vals)| vals)
}

/// A fixed set of atom keys, registered with one VM by
/// [`CoreBifEnv::pin_atom_map_schema`].
///
/// The VM keeps the keys until it stops, and registering the same keys again reuses them.
/// Create a schema once per key set and keep it, for example in a resource. Another VM
/// refuses it with [`BifErr::BadArg`].
#[derive(Clone, Debug)]
pub struct AtomMapSchema {
    table_id: u64,
    pool_id: PoolId,
    pinned: PinnedDescriptor,
    /// The keys, in the order the caller declared them.
    keys: Box<[RawWord]>,
    /// Where each declared key sits in the keys tuple.
    slots: Box<[usize]>,
}

impl AtomMapSchema {
    /// [`CoreBifEnv::pin_atom_map_schema`] for a caller outside a native function.
    #[doc(hidden)]
    pub fn pin(atoms: &AtomTable, literals: &LiteralPool, keys: &[Atom]) -> Result<Self, BifErr> {
        if keys.len() > MAX_FLATMAP_ARITY {
            return Err(BifErr::SystemLimit);
        }
        if keys.is_empty() || (1..keys.len()).any(|i| keys[..i].contains(&keys[i])) {
            return Err(BifErr::BadArg);
        }
        let keys = keys
            .iter()
            .map(|key| atoms.try_intern(key.as_str()).map(RawWord::atom))
            .collect::<Result<Box<[RawWord]>, _>>()
            .map_err(|_| BifErr::SystemLimit)?;
        let mut sorted = keys.clone();
        sorted.sort_unstable_by_key(|key| key.0);
        let pinned = literals
            .pin_flatmap_descriptor(&sorted)
            .map_err(BifErr::from_heap_err)?;
        let slots = keys
            .iter()
            .map(|key| sorted.partition_point(|other| other.0 < key.0))
            .collect();
        Ok(Self {
            table_id: atoms.table_id(),
            pool_id: literals.pool_id(),
            pinned,
            keys,
            slots,
        })
    }

    /// The number of keys.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.keys.len()
    }

    /// Always `false`: a schema has at least one key.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The position in [`FlatMapValues`] of the value for the key declared at `key_idx`.
    #[must_use]
    pub fn slot(&self, key_idx: usize) -> Option<usize> {
        self.slots.get(key_idx).copied()
    }
}

impl<'call> CoreBifEnv<'_, 'call, '_> {
    /// Looks at `val` in place.
    #[must_use]
    pub fn view(&self, val: BifVal<'call>) -> TermView<'_, 'call> {
        TermView::new(&self.ctx.heap, self.meta.atoms, val)
    }

    /// Registers the atom keys `keys` with this VM.
    ///
    /// # Errors
    ///
    /// [`BifErr::BadArg`] when `keys` is empty or repeats a key, or when the environment
    /// does not belong to a VM. [`BifErr::SystemLimit`] for more than 32 keys, or when the
    /// VM has no room for the atoms or for another key set.
    pub fn pin_atom_map_schema(&mut self, keys: &[Atom]) -> Result<AtomMapSchema, BifErr> {
        self.meta.pin_atom_map_schema(self.ctx, keys)
    }

    /// The values of `map` in [`AtomMapSchema::slot`] order, when it uses `schema`'s own
    /// keys tuple. `Ok(None)` for every other term, including a map that holds the same
    /// keys in another tuple.
    ///
    /// # Errors
    ///
    /// [`BifErr::BadArg`] when `schema` belongs to another VM.
    pub fn match_map_descriptor(
        &self,
        map: BifVal<'call>,
        schema: &AtomMapSchema,
    ) -> Result<Option<FlatMapValues<'_, 'call>>, BifErr> {
        self.meta.match_map_descriptor(self.ctx, map, schema)
    }

    /// Reads the values of a map whose keys are exactly `schema`'s into `out`, in the order
    /// the keys were declared, and returns `true`. Returns `false` when the map lacks a key
    /// or has any other. `out` holds values only after `Ok(true)`, and `None`s otherwise.
    ///
    /// # Errors
    ///
    /// [`BifErr::BadMap`] when `map` is not a map. [`BifErr::BadArg`] when `schema` belongs
    /// to another VM or `out` is not [`AtomMapSchema::len`] long.
    pub fn extract_schema_values(
        &mut self,
        map: BifVal<'call>,
        schema: &AtomMapSchema,
        out: &mut [Option<BifVal<'call>>],
    ) -> Result<bool, BifErr> {
        self.meta
            .extract_schema_values(self.ctx, &mut self.bad_culprit, map, schema, out)
    }

    /// Builds a map from `schema`'s keys and `vals`, with `vals` in
    /// [`AtomMapSchema::slot`] order, as [`FlatMapValues`] yields them. To pass values in
    /// the order the keys were declared, use [`Self::alloc_map_with_schema_input_order`].
    ///
    /// # Errors
    ///
    /// [`BifErr::BadArg`] when `schema` belongs to another VM or `vals` is not
    /// [`AtomMapSchema::len`] long. [`BifErr::SystemLimit`] when the heap has no room.
    pub fn alloc_map_with_schema(
        &mut self,
        schema: &AtomMapSchema,
        vals: &[BifVal<'call>],
    ) -> Result<BifVal<'call>, BifErr> {
        self.meta.alloc_schema_map(self.ctx, schema, vals, false)
    }

    /// Builds a map from `schema`'s keys and `vals`, with `vals` in the order the keys
    /// were declared.
    ///
    /// # Errors
    ///
    /// As [`Self::alloc_map_with_schema`].
    pub fn alloc_map_with_schema_input_order(
        &mut self,
        schema: &AtomMapSchema,
        vals: &[BifVal<'call>],
    ) -> Result<BifVal<'call>, BifErr> {
        self.meta.alloc_schema_map(self.ctx, schema, vals, true)
    }
}

impl crate::CoreBifMeta<'_> {
    #[doc(hidden)]
    pub fn pin_atom_map_schema(
        &self,
        ctx: &mut crate::BifCtx<'_>,
        keys: &[Atom],
    ) -> Result<AtomMapSchema, BifErr> {
        let literals = self.persistent_terms.ok_or(BifErr::BadArg)?.literals();
        let schema = AtomMapSchema::pin(self.atoms, literals, keys)?;
        self.cover_schema(ctx, &schema)?;
        Ok(schema)
    }

    /// Reads the values of a map whose keys are exactly `schema`'s into `out`, in the order
    /// the keys were declared, and returns `true`. Returns `false` when the map lacks a key
    /// or has any other. `out` holds values only after `Ok(true)`, and `None`s otherwise.
    ///
    /// # Errors
    ///
    /// [`BifErr::BadMap`] when `map` is not a map. [`BifErr::BadArg`] when `schema` belongs
    /// to another VM or `out` is not [`AtomMapSchema::len`] long.
    pub fn extract_schema_values<'call>(
        &self,
        ctx: &mut crate::BifCtx<'call>,
        bad_culprit: &mut RawWord,
        map: BifVal<'call>,
        schema: &AtomMapSchema,
        out: &mut [Option<BifVal<'call>>],
    ) -> Result<bool, BifErr> {
        out.fill(None);
        if out.len() != schema.len() {
            return Err(BifErr::BadArg);
        }
        self.cover_schema(ctx, schema)?;
        let heap = &ctx.heap;
        if let Some(vals) = descriptor_values(heap, map.raw(BIF_RAW), schema) {
            for (dst, &slot) in out.iter_mut().zip(&schema.slots) {
                *dst = vals
                    .get(slot)
                    .map(|&v| BifVal::from_raw_unchecked_call(BIF_RAW, v));
            }
            return Ok(true);
        }
        let Some(len) = crate::term_ops::map_len_in_heap(heap, map.raw(BIF_RAW)) else {
            *bad_culprit = map.raw(BIF_RAW);
            return Err(BifErr::BadMap);
        };
        if len != schema.len() {
            return Ok(false);
        }
        for (idx, &key) in schema.keys.iter().enumerate() {
            let Ok(val) =
                flatmap_or_hamt_get_in_heap(heap, Some(self.atoms), map.raw(BIF_RAW), key)
            else {
                out.fill(None);
                return Ok(false);
            };
            out[idx] = Some(BifVal::from_raw_unchecked_call(BIF_RAW, val));
        }
        Ok(true)
    }

    #[doc(hidden)]
    pub fn alloc_schema_map<'call>(
        &self,
        ctx: &mut crate::BifCtx<'call>,
        schema: &AtomMapSchema,
        vals: &[BifVal<'call>],
        input_order: bool,
    ) -> Result<BifVal<'call>, BifErr> {
        if vals.len() != schema.len() {
            return Err(BifErr::BadArg);
        }
        self.cover_schema(ctx, schema)?;
        let mut buf = [RawWord::nil(); MAX_FLATMAP_ARITY];
        for (idx, val) in vals.iter().enumerate() {
            buf[if input_order { schema.slots[idx] } else { idx }] = val.raw(BIF_RAW);
        }
        let words = &buf[..vals.len()];
        let heap = &mut ctx.heap;
        admit_words(heap, 2 + words.len(), words)?;
        let PinnedDescriptor {
            flags, keys_word, ..
        } = schema.pinned;
        alloc_flatmap_with_descriptor_raw(heap, flags, keys_word, words)
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .map_err(BifErr::from_heap_err)
    }

    /// Checks that `schema` belongs to this VM and makes its keys readable on this heap.
    #[doc(hidden)]
    pub fn cover_schema(
        &self,
        ctx: &mut crate::BifCtx<'_>,
        schema: &AtomMapSchema,
    ) -> Result<(), BifErr> {
        let literals = self.persistent_terms.ok_or(BifErr::BadArg)?.literals();
        if schema.table_id != self.atoms.table_id() || schema.pool_id != literals.pool_id() {
            return Err(BifErr::BadArg);
        }
        let heap = &mut ctx.heap;
        if heap.effective_lit().version() < schema.pinned.version {
            heap.request_literals(&literals.covering(schema.pinned.version));
        }
        if heap.effective_lit().pool_id() != Some(schema.pool_id) {
            return Err(BifErr::BadArg);
        }
        Ok(())
    }

    /// Reads a map descriptor from the current heap view.
    #[doc(hidden)]
    pub fn match_map_descriptor<'a, 'call>(
        &self,
        ctx: &'a crate::BifCtx<'call>,
        map: BifVal<'call>,
        schema: &AtomMapSchema,
    ) -> Result<Option<FlatMapValues<'a, 'call>>, BifErr> {
        let literals = self.persistent_terms.ok_or(BifErr::BadArg)?.literals();
        if schema.table_id != self.atoms.table_id() || schema.pool_id != literals.pool_id() {
            return Err(BifErr::BadArg);
        }
        if ctx.heap.effective_lit().pool_id() != Some(schema.pool_id) {
            return Ok(None);
        }
        Ok(descriptor_values(&ctx.heap, map.raw(BIF_RAW), schema).map(FlatMapValues::new))
    }
}
