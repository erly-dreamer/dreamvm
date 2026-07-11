//! `dreamvm-nif` -- the typed conversion layer of the native boundary
//! (ADR 0025 NIF-2; reworked to the v0.8 interop codec at increment B1,
//! `docs/rust-interop/02-terms-and-codec.md`).
//!
//! The public surface is the VIEW type plus three traits:
//!
//! - [`TermRef`] -- THE borrowed view of a term. Read-only, `Copy`,
//!   word-sized, `!Send`. Its lifetime names the backing that keeps the
//!   bytes alive (a call slot, a received message, a detached term).
//! - [`Decode`] -- decode an OWNED Rust value out of a [`TermRef`]. The
//!   tier-portable bound: a handler generic over `Decode` runs unchanged
//!   on every process tier.
//! - [`DecodeRef`] -- decode a BORROWED value (`&'a str`, `&'a [u8]`)
//!   zero-copy. Honestly tier-bound: you can only borrow where a backing
//!   exists.
//! - [`Encode`] -- encode a Rust value into the opaque [`TermBuilder`]
//!   sink. Authors rarely call it directly; `send`/`reply`/`call` and the
//!   derives invoke it.
//!
//! plus `#[derive(Decode, DecodeRef, Encode)]` (the `derive` feature, on by
//! default) for structs and enums.
//!
//! ## The law: borrow lifetime == backing lifetime
//!
//! There is no public bare term word in this API. A borrowed view is always
//! `TermRef<'a>` (or a decoded borrow carrying the same `'a`), and `'a`
//! names the thing that keeps the bytes alive. Slot-backed borrows are
//! lifetime-invalidated by any suspend (the suspend verbs take `&mut Env`);
//! message-backed borrows survive suspends because their backing is
//! detached storage no collection moves. See
//! `docs/rust-interop/03-env-and-suspend.md`. (The VM-internal `Term(u64)`
//! word continues to exist below the boundary; the `#[doc(hidden)]` seams
//! here are how the dispatch layer and the derives reach it.)
//!
//! ## Decode is atom-table-free (the atom-safety invariant)
//!
//! The conversion layer never creates atoms from decoded input; an unknown
//! atom decodes to an error, so untrusted input cannot grow the atom table.
//! Structurally guaranteed here: `erly_symbols::Atom` is an `Arc<str>` with
//! content-based equality, so atom-typed decode compares **by string
//! content** -- it touches neither the atom table nor any interner. Encode
//! interns only first-party compile-time names (`Atom::known`), bounded by
//! the type, not by input.
//!
//! ## The arena precondition for `Encode`
//!
//! Encoding allocates through the per-thread term arena / cons pool, so it
//! must run on a thread that has one: every scheduler slot, and -- for
//! tests -- any thread (the pool lazy-initialises per thread).
//!
//! ## Encode-side cost legibility
//!
//! Encoding borrowed bytes (`&[u8]`, `&str`) is deliberately NOT
//! implemented: the old typed layer silently copied them. Encode an owned
//! buffer (`Vec<u8>`, `String`) -- the copy into the term arena is then the
//! one visible, unavoidable transfer -- or make the copy explicit with
//! `.to_vec()` at the call site. (Further encode-side legibility work --
//! an owning binary handoff that avoids even that copy -- is increment
//! B2's "encode-side copy legibility" item.)

use std::marker::PhantomData;

use dreamvm_term::{ReprView, Term};

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{Decode, DecodeRef, Encode};

// NIF-3: the resource surface is part of the public NIF-author prelude. Re-export
// it here so an author writes `use dreamvm_nif::{Resource, resource, OnOwnerDown};`.
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::resource;
pub use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceState, resource_info_all,
    resource_info_one,
};
pub use dreamvm_term::ResourceRef;

// ---------------------------------------------------------------------------
// TermRef -- the borrowed view
// ---------------------------------------------------------------------------

/// THE borrowed view of a term (v0.8 B1, `02-terms-and-codec.md`).
///
/// Read-only, `Copy`, word-sized. `'a` is the lifetime of the term's
/// BACKING -- the call slot, received message, or detached owner that keeps
/// the bytes alive. `TermRef` is deliberately **`!Send`**: a borrowed view
/// must never cross threads (the only term shape that may is a detached
/// owner), and the compile error this produces is a load-bearing part of
/// the borrow law (tribunal case F5).
#[derive(Clone, Copy)]
pub struct TermRef<'a> {
    term: &'a Term,
    /// `*const ()` makes the view `!Send`/`!Sync` while staying `Copy`.
    _not_send: PhantomData<*const ()>,
}

impl<'a> TermRef<'a> {
    /// Wrap a VM-internal term word. The seam the dispatch layer, the
    /// derives, and the test facade use -- NOT a stable public API (the
    /// public surface never names `Term`).
    #[doc(hidden)]
    #[inline]
    pub fn new(term: &'a Term) -> Self {
        Self {
            term,
            _not_send: PhantomData,
        }
    }

    /// The underlying term word, for the VM-internal call sites the public
    /// API deliberately hides.
    #[doc(hidden)]
    #[inline]
    pub fn raw(self) -> &'a Term {
        self.term
    }

    /// Decode an owned value out of this view.
    #[inline]
    pub fn decode<T: Decode>(self) -> Result<T, ConvError> {
        T::decode(self)
    }

    /// Decode a borrowed value out of this view (zero-copy where the impl
    /// borrows).
    #[inline]
    pub fn decode_ref<T: DecodeRef<'a>>(self) -> Result<T, ConvError> {
        T::decode_ref(self)
    }
}

impl std::fmt::Debug for TermRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Delegate to the term's own Debug -- the view adds nothing.
        self.term.fmt(f)
    }
}

// ---------------------------------------------------------------------------
// TermBuilder -- the opaque construction sink
// ---------------------------------------------------------------------------

/// The opaque term-construction sink [`Encode`] writes into.
///
/// Keeps the "no public bare term" rule airtight: an `Encode` impl produces
/// its term through this sink, and only the `#[doc(hidden)]` seams (used by
/// the dispatch layer, the derives, and the send/reply verbs) ever see the
/// underlying word. Construction allocates through the ambient per-slot
/// arena (see the crate-level "arena precondition").
pub struct TermBuilder {
    out: Option<Term>,
}

impl TermBuilder {
    /// A fresh, empty sink. Internal seam (the verbs and derives make one
    /// per encode).
    #[doc(hidden)]
    #[inline]
    pub fn new() -> Self {
        Self { out: None }
    }

    /// Produce the encoded term. An `Encode` impl calls this exactly once;
    /// the derives and scalar impls uphold that contract.
    #[doc(hidden)]
    #[inline]
    pub fn produce(&mut self, term: Term) {
        debug_assert!(self.out.is_none(), "Encode must produce exactly one term");
        self.out = Some(term);
    }

    /// Take the produced term. Internal seam.
    #[doc(hidden)]
    #[inline]
    pub fn finish(self) -> Term {
        self.out
            .expect("Encode must produce exactly one term before finish()")
    }
}

impl Default for TermBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Encode a value to a term word at the VM-internal seam. What the dispatch
/// layer / verbs call; not a stable public API.
#[doc(hidden)]
#[inline]
pub fn encode_to_term<T: Encode + ?Sized>(v: &T) -> Term {
    let mut b = TermBuilder::new();
    v.encode(&mut b);
    b.finish()
}

/// VM-internal ergonomic extension: encode `self` to a bare term word.
/// Blanket over every [`Encode`] type -- the method-call sibling of
/// [`encode_to_term`] for the internal call sites (bif crates, dispatch).
/// Not a stable public API; the public surface never names `Term`.
#[doc(hidden)]
pub trait EncodeExt: Encode {
    #[inline]
    fn to_term(&self) -> Term {
        encode_to_term(self)
    }
}
#[doc(hidden)]
impl<T: Encode + ?Sized> EncodeExt for T {}

// ---------------------------------------------------------------------------
// The traits
// ---------------------------------------------------------------------------

/// Decode an OWNED Rust value out of a [`TermRef`].
///
/// The tier-portable bound: owned outputs (`String`, `Vec<T>`, structs)
/// carry no borrow, so a handler generic over `Decode` runs unchanged on
/// the fiber, async, and thread tiers. Decode is pure: it reads the term,
/// allocates only the owned value, and never grows the atom table.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be decoded from a term",
    label = "not a `Decode` type",
    note = "derive it with `#[derive(Decode)]`, or decode a type that already \
            implements `Decode` (scalars, `String`, `Vec<u8>`, atoms, resources)"
)]
pub trait Decode: Sized {
    /// Decode `t`, or report why it did not match this type.
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError>;
}

/// Decode a BORROWED value out of a [`TermRef`] -- the zero-copy fast path.
///
/// `'a` is the term's backing lifetime; a borrowing impl (`&'a [u8]`,
/// `&'a str`) aliases the term's byte backing with **zero copy**. Honestly
/// tier-bound: you can only borrow where a backing exists, and a borrow
/// from a call slot cannot cross a suspend (the borrow law).
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be decoded as a borrow from a term",
    label = "not a `DecodeRef` type",
    note = "`DecodeRef` is the zero-copy set (`&str`, `&[u8]`, and types whose \
            fields all borrow); this type only produces owned values -- decode \
            it with `Decode` instead"
)]
pub trait DecodeRef<'a>: Sized {
    /// Decode `t` as a borrow of its backing, or report why it did not
    /// match this type.
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError>;
}

/// Encode a Rust value into the opaque [`TermBuilder`] sink.
///
/// Invoked by `send`/`reply`/`call` and the derives; authors rarely call it
/// directly. Encoding allocates through the ambient per-slot arena.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be encoded into a term",
    label = "not an `Encode` type",
    note = "derive it with `#[derive(Encode)]`. Borrowed bytes (`&[u8]`, `&str`) \
            are deliberately not encodable -- the copy must be visible: pass an \
            owned `Vec<u8>` / `String` (`.to_vec()` / `.to_owned()`)"
)]
pub trait Encode {
    /// Encode `self` into the sink. Must produce exactly one term.
    fn encode(&self, b: &mut TermBuilder);
}

/// Why a decode failed.
///
/// Rich and testable so a decode test can assert on the shape; folds to
/// `error:badarg` at the BIF boundary via [`From<ConvError>`] for
/// [`dreamvm_error::Exception`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvError {
    /// The term was not the shape this type expects (`expected` names it).
    WrongType {
        /// A human-readable name of the expected shape (`"integer"`, ...).
        expected: &'static str,
    },
    /// The term was an integer, but outside the target width's range.
    IntRange {
        /// The target Rust integer type (`"u32"`, ...).
        target: &'static str,
    },
    /// A binary decoded as `&str`/`String` was not valid UTF-8.
    Utf8,
    /// A derived struct field was absent from the source map.
    MissingKey {
        /// The Erlang key name (atom) that was expected.
        key: &'static str,
    },
    /// A derived enum tag atom matched no variant.
    UnknownVariant,
    /// A derived struct source map had a non-atom key.
    NonAtomKey,
}

impl std::fmt::Display for ConvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConvError::WrongType { expected } => write!(f, "expected {expected}"),
            ConvError::IntRange { target } => write!(f, "integer out of range for {target}"),
            ConvError::Utf8 => f.write_str("binary is not valid UTF-8"),
            ConvError::MissingKey { key } => write!(f, "missing key {key}"),
            ConvError::UnknownVariant => f.write_str("no variant matched the tag atom"),
            ConvError::NonAtomKey => f.write_str("map key is not an atom"),
        }
    }
}

impl std::error::Error for ConvError {}

impl From<ConvError> for dreamvm_error::Exception {
    /// Every decode failure surfaces to Erlang as `error:badarg` -- the same
    /// contract a C NIF's `enif_get_*` failure produces. Built via
    /// `badarg_no_interner` so the conversion path needs no atom interner.
    fn from(_e: ConvError) -> Self {
        dreamvm_error::Exception::badarg_no_interner()
    }
}

// --- integer scalars -------------------------------------------------------
//
// Decode routes through both integer reprs: `as_int` covers the i61 smallint
// fast path; `BigInt` covers i64-range values above the i61 boundary AND true
// bignums (`Term::int(i64::MAX)` boxes as a bignum, so a smallint-only decode
// would wrongly reject legitimate large integers). Out-of-range for the target
// width is `IntRange`, matching a C NIF's `enif_get_*` returning false.

#[inline]
fn narrow_int<T: TryFrom<i64>>(i: i64, target: &'static str) -> Result<T, ConvError> {
    T::try_from(i).map_err(|_| ConvError::IntRange { target })
}

macro_rules! impl_int {
    ($t:ty, $expected:literal, $to_big:ident, |$s:ident| $enc:expr) => {
        impl Decode for $t {
            #[inline]
            fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
                match t.raw().view() {
                    ReprView::Int(i) => narrow_int::<$t>(i, $expected),
                    ReprView::BigInt(b) => num_traits::ToPrimitive::$to_big(b)
                        .ok_or(ConvError::IntRange { target: $expected }),
                    _ => Err(ConvError::WrongType {
                        expected: "integer",
                    }),
                }
            }
        }

        // A Copy scalar owns its data and carries no borrow, so it satisfies
        // `DecodeRef<'a>` for ANY `'a` -- decoding an owned copy. This is what
        // lets a zero-copy `#[derive(DecodeRef)]` struct hold a scalar field
        // alongside its `&str`/`&[u8]` borrows. `String`/`Vec<u8>` deliberately
        // stay `Decode`-only: they allocate, so borrowing is `&str`/`&[u8]`.
        impl<'a> DecodeRef<'a> for $t {
            #[inline]
            fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
                <Self as Decode>::decode(t)
            }
        }

        impl Encode for $t {
            #[inline]
            fn encode(&self, b: &mut TermBuilder) {
                let $s = *self;
                b.produce($enc)
            }
        }
    };
}

// Widths that always fit i64 encode via `Term::int`; the two that can exceed it
// (u64, usize) encode via `Term::bigint`, which demotes back to a smallint when
// the value fits (so small values still land as immediates).
impl_int!(i8, "i8", to_i8, |s| Term::int(i64::from(s)));
impl_int!(i16, "i16", to_i16, |s| Term::int(i64::from(s)));
impl_int!(i32, "i32", to_i32, |s| Term::int(i64::from(s)));
impl_int!(i64, "i64", to_i64, |s| Term::int(s));
impl_int!(isize, "isize", to_isize, |s| Term::int(s as i64));
impl_int!(u8, "u8", to_u8, |s| Term::int(i64::from(s)));
impl_int!(u16, "u16", to_u16, |s| Term::int(i64::from(s)));
impl_int!(u32, "u32", to_u32, |s| Term::int(i64::from(s)));
impl_int!(u64, "u64", to_u64, |s| Term::bigint(
    num_bigint::BigInt::from(s)
));
impl_int!(usize, "usize", to_usize, |s| Term::bigint(
    num_bigint::BigInt::from(s)
));

// --- other scalars ---------------------------------------------------------

impl Decode for bool {
    /// Decodes the atoms `true`/`false` by **string content** -- the
    /// atom-safety pattern: no atom-table lookup, no interner, unknown atom ->
    /// `WrongType`.
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        let atom = t.raw().as_atom().ok_or(ConvError::WrongType {
            expected: "boolean",
        })?;
        match atom.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(ConvError::WrongType {
                expected: "boolean",
            }),
        }
    }
}

impl<'a> DecodeRef<'a> for bool {
    #[inline]
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        <Self as Decode>::decode(t)
    }
}

impl Encode for bool {
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        // First-party name -> untabled atom; bounded by the type, not by input.
        b.produce(Term::atom(erly_symbols::Atom::known(if *self {
            "true"
        } else {
            "false"
        })))
    }
}

impl Decode for f64 {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        t.raw()
            .as_float()
            .ok_or(ConvError::WrongType { expected: "float" })
    }
}

impl<'a> DecodeRef<'a> for f64 {
    #[inline]
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        <Self as Decode>::decode(t)
    }
}

impl Encode for f64 {
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::float(*self))
    }
}

impl Decode for f32 {
    /// Decodes a BEAM float (always f64) and narrows. Documented lossy: values
    /// outside f32's range become +/-inf, matching a plain `as f32` cast.
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        t.raw()
            .as_float()
            .map(|v| v as f32)
            .ok_or(ConvError::WrongType { expected: "float" })
    }
}

impl<'a> DecodeRef<'a> for f32 {
    #[inline]
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        <Self as Decode>::decode(t)
    }
}

impl Encode for f32 {
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::float(f64::from(*self)))
    }
}

/// An atom decodes to / encodes from the canonical `erly_symbols::Atom`
/// (`Arc<str>`). Decode **clones** the existing content-addressed atom -- it
/// does not intern, so it cannot grow the atom table.
impl Decode for erly_symbols::Atom {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        t.raw()
            .as_atom()
            .map(|a| a.atom().clone())
            .ok_or(ConvError::WrongType { expected: "atom" })
    }
}

impl Encode for erly_symbols::Atom {
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::atom(self.clone()))
    }
}

// --- the zero-copy borrowing set (DecodeRef ONLY -- owned decode is Decode,
// --- and borrowed ENCODE is deliberately absent: the copy must be visible) --

impl<'a> DecodeRef<'a> for &'a [u8] {
    /// **Zero-copy**: aliases the term's byte backing. A sub-byte (non
    /// byte-aligned) bitstring or a non-binary term is `WrongType`.
    #[inline]
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        t.raw()
            .as_binary()
            .ok_or(ConvError::WrongType { expected: "binary" })
    }
}

impl<'a> DecodeRef<'a> for &'a str {
    /// **Zero-copy**: aliases the term's byte backing, then validates UTF-8
    /// (invalid -> `Utf8`).
    #[inline]
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        let bytes = t
            .raw()
            .as_binary()
            .ok_or(ConvError::WrongType { expected: "binary" })?;
        std::str::from_utf8(bytes).map_err(|_| ConvError::Utf8)
    }
}

// --- owned counterparts (allocate; not part of the zero-alloc set) ---------

impl Decode for Vec<u8> {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        t.raw()
            .as_binary()
            .map(<[u8]>::to_vec)
            .ok_or(ConvError::WrongType { expected: "binary" })
    }
}

impl Encode for Vec<u8> {
    /// Copies the buffer into the term arena -- the one visible, unavoidable
    /// transfer for an owned byte buffer under a `&self` encode. (An owning
    /// handoff that avoids it is B2's encode-legibility item.)
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::binary(self.clone()))
    }
}

impl Decode for String {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        <&str>::decode_ref(t).map(str::to_owned)
    }
}

impl Encode for String {
    /// Copies the bytes into the term arena (see `Vec<u8>`'s note).
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::binary(self.as_bytes().to_vec()))
    }
}

// --- resource handles (NIF-3) ----------------------------------------------

/// Decode a typed [`Resource<T>`] out of a resource term (`enif_get_resource`
/// analog). Fails with `WrongType` if the term is not a resource, or if its
/// backing type is not `Resource<T>` for this `T` (see
/// `Resource::from_resource_ref` for the custom-`ErasedResource` caveat).
///
/// The returned handle shares the term's allocation; it is not a copy (the
/// handle is owned, ref-counted -- which is why this is `Decode`, not
/// `DecodeRef`).
impl<T: ResourceState> Decode for Resource<T> {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        let rref = t.raw().as_resource().ok_or(ConvError::WrongType {
            expected: "resource",
        })?;
        Resource::from_resource_ref(rref).map_err(|_| ConvError::WrongType {
            expected: "resource",
        })
    }
}

/// Encode a [`Resource<T>`] into an opaque resource term (`enif_make_resource`
/// analog). The term shares the handle's allocation; when the last term / handle
/// is collected the resource is dropped (or force-closed by the GC hook first).
impl<T: ResourceState> Encode for Resource<T> {
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::resource(self.as_resource_ref()))
    }
}

/// Runtime helpers the `#[derive(Decode, DecodeRef, Encode)]` expansion calls.
/// Not a stable API -- the derive is the only intended caller, so a user crate
/// needs only `dreamvm-nif` as a dependency (not `dreamvm-term`). Hidden from
/// docs.
#[doc(hidden)]
pub mod __private {
    use super::{ConvError, Decode, DecodeRef, Encode, TermBuilder, TermRef};
    use dreamvm_term::ReprView;

    /// Re-exported so derive-generated code needs only `dreamvm-nif` as a dep.
    pub use dreamvm_term::Term;

    // --- encode helpers ---

    /// An untabled atom term from a first-party (compile-time) name.
    #[inline]
    pub fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::known(name))
    }

    #[inline]
    pub fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    #[inline]
    pub fn map(pairs: Vec<(Term, Term)>) -> Term {
        Term::map_from_pairs(pairs)
    }

    /// Encode a value to a bare term (derive-internal composition seam).
    #[inline]
    pub fn encode<T: Encode + ?Sized>(v: &T) -> Term {
        let mut b = TermBuilder::new();
        v.encode(&mut b);
        b.finish()
    }

    // --- decode helpers ---

    /// Content-compare a term's atom name (borrowing, no table interaction).
    #[inline]
    fn atom_name_is(t: &Term, name: &str) -> bool {
        t.as_atom()
            .map(|a| a.atom().as_str() == name)
            .unwrap_or(false)
    }

    /// The atom name of a term, if it is an atom (borrowed `&str`). Used for
    /// enum unit-variant tags.
    #[inline]
    pub fn tag_name(t: &Term) -> Option<&str> {
        t.as_atom().map(|a| a.atom().as_str())
    }

    /// The tag atom of a `{tag, ..}` tuple, if `t` is a tuple whose first
    /// element is an atom. Used for enum tuple/struct-variant dispatch.
    #[inline]
    pub fn tuple_tag(t: &Term) -> Option<&str> {
        t.as_tuple()
            .and_then(|e| e.first())
            .and_then(|f| f.as_atom())
            .map(|a| a.atom().as_str())
    }

    /// Look up a map value by field name, comparing keys by atom **content**
    /// (alloc-free, atom-table-free). Covers both the small sorted-map and the
    /// large HAMT reprs.
    #[inline]
    pub fn map_get<'a>(map: &'a Term, name: &str) -> Option<&'a Term> {
        match map.view() {
            ReprView::Map(sm) => sm
                .as_slice()
                .iter()
                .find(|(k, _)| atom_name_is(k, name))
                .map(|(_, v)| v),
            ReprView::HamtMap(h) => h
                .iter()
                .find(|(k, _)| atom_name_is(k, name))
                .map(|(_, v)| v),
            _ => None,
        }
    }

    /// Decode a required map field (owned).
    #[inline]
    pub fn map_field<T: Decode>(map: &Term, name: &'static str) -> Result<T, ConvError> {
        let v = map_get(map, name).ok_or(ConvError::MissingKey { key: name })?;
        T::decode(TermRef::new(v))
    }

    /// Decode a map field, falling back to `Default` when the key is absent
    /// (`#[term(default)]`).
    #[inline]
    pub fn map_field_or_default<T: Decode + Default>(
        map: &Term,
        name: &'static str,
    ) -> Result<T, ConvError> {
        match map_get(map, name) {
            Some(v) => T::decode(TermRef::new(v)),
            None => Ok(T::default()),
        }
    }

    /// Decode an OPTIONAL map field (`Option<T>` -- the field-addition
    /// mechanism): an absent key is `None`, a present key decodes its INNER
    /// `T`. `T` here is the inner type; the derive infers it from the field's
    /// `Option<T>`.
    #[inline]
    pub fn map_field_optional<T: Decode>(map: &Term, name: &str) -> Result<Option<T>, ConvError> {
        match map_get(map, name) {
            Some(v) => Ok(Some(T::decode(TermRef::new(v))?)),
            None => Ok(None),
        }
    }

    // --- borrowed (DecodeRef) counterparts of the map/tuple helpers ---
    //
    // Same lookups, threading the term's backing lifetime `'a` through so the
    // decoded borrow aliases it. Split from the owned helpers rather than made
    // generic over the trait because `Decode` and `DecodeRef<'a>` have
    // different method signatures.

    /// Decode a required map field by borrowing (`DecodeRef`).
    #[inline]
    pub fn map_field_ref<'a, T: DecodeRef<'a>>(
        map: &'a Term,
        name: &'static str,
    ) -> Result<T, ConvError> {
        let v = map_get(map, name).ok_or(ConvError::MissingKey { key: name })?;
        T::decode_ref(TermRef::new(v))
    }

    /// Decode a `#[term(default)]` map field by borrowing, defaulting on absent.
    #[inline]
    pub fn map_field_or_default_ref<'a, T: DecodeRef<'a> + Default>(
        map: &'a Term,
        name: &'static str,
    ) -> Result<T, ConvError> {
        match map_get(map, name) {
            Some(v) => T::decode_ref(TermRef::new(v)),
            None => Ok(T::default()),
        }
    }

    /// Decode an optional map field by borrowing (`Option<T>` tolerance).
    #[inline]
    pub fn map_field_optional_ref<'a, T: DecodeRef<'a>>(
        map: &'a Term,
        name: &str,
    ) -> Result<Option<T>, ConvError> {
        match map_get(map, name) {
            Some(v) => Ok(Some(T::decode_ref(TermRef::new(v))?)),
            None => Ok(None),
        }
    }

    /// Borrow a term's tuple elements, requiring an exact arity.
    #[inline]
    pub fn tuple_of_arity(t: &Term, arity: usize) -> Result<&[Term], ConvError> {
        match t.as_tuple() {
            Some(elems) if elems.len() == arity => Ok(elems),
            _ => Err(ConvError::WrongType { expected: "tuple" }),
        }
    }

    /// Decode the `i`th element of a borrowed tuple slice (owned).
    #[inline]
    pub fn elem<T: Decode>(elems: &[Term], i: usize) -> Result<T, ConvError> {
        T::decode(TermRef::new(&elems[i]))
    }

    /// Decode the `i`th element of a borrowed tuple slice (`DecodeRef`),
    /// aliasing the slice's backing lifetime.
    #[inline]
    pub fn elem_ref<'a, T: DecodeRef<'a>>(elems: &'a [Term], i: usize) -> Result<T, ConvError> {
        T::decode_ref(TermRef::new(&elems[i]))
    }
}
