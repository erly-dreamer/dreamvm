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
//!   sink. Most types derive it. A hand-written implementation can delegate
//!   to another `Encode` value without exposing DREAM's internal term word.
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
//! buffer ([`Bytes`], `String`) -- or make the copy explicit with `.to_vec()`
//! at the call site. Under the `&self` [`Encode::encode`] an owned buffer
//! still copies into the term arena (the one visible transfer); the by-value
//! [`Encode::encode_owned`] seam (driven by `send`/`reply`/`call` when they
//! OWN the payload) MOVES the buffer instead, eliding even that copy. This is
//! B2's encode-legibility refinement.
//!
//! ## The container shapes (v0.8 B2)
//!
//! `Vec<T>` <-> a proper LIST, tuples `(A, ..)` <-> `{A, ..}`, `Option<T>`
//! <-> the value or the atom `nil`, `HashMap`/`BTreeMap` <-> a map. A byte
//! buffer is therefore [`Bytes`] (or `&[u8]`), NOT `Vec<u8>` -- `Vec<u8>` is a
//! list of small integers, mirroring the `serde_bytes` split (a coherence
//! requirement: a blanket `Vec<T>` list impl and a `Vec<u8>` binary impl
//! cannot coexist). Bignum targets are `i128`/`u128`/[`BigInt`]; [`IoData`]
//! is the decode-only iodata/iolist flatten target.

extern crate self as dreamvm_nif;

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::marker::PhantomData;

use dreamvm_term::{OffHeapTerm, ReprView, Term};

pub use dreamvm_error::Class as ExceptionClass;

/// Re-exported so a native crate can name the arbitrary-precision integer
/// target without a direct `num-bigint` dependency (`i128`/`u128`/[`BigInt`]
/// are the B2 bignum decode/encode set).
pub use num_bigint::BigInt;

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{Decode, DecodeRef, Encode, Inspect};

// NIF-3: the resource surface is part of the public NIF-author prelude. Re-export
// it here so an author writes `use dreamvm_nif::{Resource, resource, OnOwnerDown};`.
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::resource;
pub use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceState, resource_info_all,
    resource_info_one,
};
pub use dreamvm_term::ResourceRef;

// v0.8 C4: typed BEAM imports (calling Erlang/Elixir from Rust). The
// `#[beam_module]` / `#[import]` macros generate over this surface.
pub mod imports;
pub use imports::ImportError;
// `#[beam_module]` consumes its whole `mod` body, so the inner `#[import]` /
// `#[import(inline)]` is an inert helper it parses -- not a separate macro.
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::beam_module;

// v0.8 C6: typed `application:get_env` accessors (reading BEAM config from
// Rust). The `#[app_env]` / `#[env]` macros generate over this surface, the
// config twin of `#[beam_module]` / `#[import]`.
pub mod app_env;
pub use app_env::{AppEnvError, AppEnvHost};
// `#[app_env]` consumes its whole `mod` body, so the inner `#[env]` is an inert
// helper it parses -- not a separate macro (mirrors `#[import]`).
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::app_env;

/// Re-exported so `#[import]`-generated code needs only `dreamvm-nif` as a dep
/// to submit its [`imports::BeamImportRegistration`] to the inventory set.
#[doc(hidden)]
pub use inventory;

#[doc(hidden)]
pub mod traits;
pub use traits::{Decode, DecodeRef, Encode, Inspect};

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

    /// Detach this borrowed view into an owning, thread-safe term.
    ///
    /// The copy is explicit in the method name: the returned value no longer
    /// borrows the call slot or received message that backs this view.
    #[inline]
    pub fn to_owned(self) -> OwnedTerm {
        OwnedTerm(OffHeapTerm::detach(self.term))
    }
}

impl std::fmt::Debug for TermRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Delegate to the term's own Debug -- the view adds nothing.
        self.term.fmt(f)
    }
}

// ---------------------------------------------------------------------------
// OwnedTerm -- the detached public owner
// ---------------------------------------------------------------------------

/// An owning, heap-independent BEAM term.
///
/// `OwnedTerm` is the only public term shape that may cross threads or outlive
/// a borrow. Use [`OwnedTerm::encode`] to build one from a Rust value,
/// [`OwnedTerm::borrow`] to inspect or decode it, and [`TermRef::to_owned`] to
/// detach an existing borrowed term. The VM's bare term word remains private.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OwnedTerm(OffHeapTerm);

impl OwnedTerm {
    /// Encode `value` and detach the resulting term into owned storage.
    #[inline]
    pub fn encode<T: Encode + ?Sized>(value: &T) -> Self {
        Self(OffHeapTerm::detach(&encode_to_term(value)))
    }

    /// Encode an owned value, moving owned buffers where their codec supports
    /// the owned-handoff optimization.
    #[inline]
    pub fn encode_owned<T: Encode>(value: T) -> Self {
        Self(OffHeapTerm::detach(&encode_owned_to_term(value)))
    }

    /// Borrow this owned value as the canonical read-only term view.
    #[inline]
    pub fn borrow(&self) -> TermRef<'_> {
        TermRef::new(self.0.as_term())
    }

    /// Decode an owned Rust value from this term.
    #[inline]
    pub fn decode<T: Decode>(&self) -> Result<T, ConvError> {
        self.borrow().decode()
    }

    /// Compare with BEAM's coercing arithmetic order (`==` family).
    ///
    /// `Ord` uses BEAM's exact total term order, where integer `1` sorts before
    /// float `1.0`; this method treats those numerically equal values as equal.
    #[inline]
    pub fn cmp_arith(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp_arith(&other.0)
    }

    /// Wrap a VM-internal term at a cross-crate implementation seam.
    #[doc(hidden)]
    #[inline]
    pub fn from_raw(term: &Term) -> Self {
        Self(OffHeapTerm::detach(term))
    }

    /// Return the VM-internal term at a cross-crate implementation seam.
    #[doc(hidden)]
    #[inline]
    pub fn into_raw(self) -> Term {
        self.0.into_term()
    }
}

impl Decode for OwnedTerm {
    #[inline]
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        Ok(term.to_owned())
    }
}

impl Encode for OwnedTerm {
    #[inline]
    fn encode(&self, builder: &mut TermBuilder) {
        builder.produce(self.0.as_term().clone());
    }

    #[inline]
    fn encode_owned(self, builder: &mut TermBuilder) {
        builder.produce(self.into_raw());
    }
}

/// A BEAM exception detached from the process that raised it.
///
/// The class and reason are preserved exactly. The stacktrace contains the
/// runner's captured frames, or `[]` when the runtime has none. Both terms are
/// owned so the exception can cross the scheduler boundary and outlive the
/// runner process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamException {
    /// Whether the runner raised an `error`, `exit`, or `throw`.
    pub class: ExceptionClass,
    /// The unmodified exception reason.
    pub reason: OwnedTerm,
    /// The materialised BEAM stacktrace, or `[]` when the exception has none.
    pub stacktrace: OwnedTerm,
}

impl std::fmt::Display for BeamException {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{:?}", self.class.as_str(), self.reason)
    }
}

impl std::error::Error for BeamException {}

// ---------------------------------------------------------------------------
// TermBuilder -- the opaque construction sink
// ---------------------------------------------------------------------------

/// The opaque term-construction sink [`Encode`] writes into.
///
/// Keeps the "no public bare term" rule airtight: an `Encode` impl produces
/// its term through this sink without naming the underlying word. Most
/// structured types should derive [`Encode`]. A transparent wrapper can
/// implement it by delegating to its inner value:
///
/// ```
/// use dreamvm_nif::{Encode, TermBuilder};
///
/// struct UserId(u64);
///
/// impl Encode for UserId {
///     fn encode(&self, builder: &mut TermBuilder) {
///         self.0.encode(builder);
///     }
/// }
/// ```
///
/// Construction allocates through the ambient per-slot arena (see the
/// crate-level "arena precondition").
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

/// Encode a value to a term word BY VALUE, driving the owned-handoff seam
/// ([`Encode::encode_owned`]). What the verbs call when they OWN the argument
/// (`send`/`reply`/`call` consume their payload), so an owned buffer moves
/// rather than clones. Not a stable public API.
#[doc(hidden)]
#[inline]
pub fn encode_owned_to_term<T: Encode>(v: T) -> Term {
    let mut b = TermBuilder::new();
    v.encode_owned(&mut b);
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

    /// By-value sibling of [`to_term`](Self::to_term): consumes `self` through
    /// the owned-handoff seam so an owned buffer moves instead of cloning.
    #[inline]
    fn into_term(self) -> Term
    where
        Self: Sized,
    {
        encode_owned_to_term(self)
    }
}
#[doc(hidden)]
impl<T: Encode + ?Sized> EncodeExt for T {}

// ---------------------------------------------------------------------------
// The traits
// ---------------------------------------------------------------------------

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
    /// A `Vec<T>` decode walked an IMPROPER list (`[a | b]`): the cons spine
    /// ended in a non-nil, non-cons tail. A proper list is required -- the tail
    /// is never silently truncated (B6 codec rule, `02-terms-and-codec.md`).
    ImproperList,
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
            ConvError::ImproperList => {
                f.write_str("improper list where a proper list was expected")
            }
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

// --- canonical BEAM identities --------------------------------------------

impl Decode for erly_symbols::Pid {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        term.raw()
            .as_pid()
            .map(|pid| pid.inner().clone())
            .ok_or(ConvError::WrongType { expected: "pid" })
    }
}

impl Encode for erly_symbols::Pid {
    fn encode(&self, builder: &mut TermBuilder) {
        builder.produce(Term::pid(dreamvm_term::Pid::new(self.clone())));
    }
}

impl Decode for erly_symbols::Ref {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        term.raw()
            .as_reference()
            .map(|reference| reference.inner().clone())
            .ok_or(ConvError::WrongType {
                expected: "reference",
            })
    }
}

impl Encode for erly_symbols::Ref {
    fn encode(&self, builder: &mut TermBuilder) {
        builder.produce(Term::reference(dreamvm_term::Ref::new(self.clone())));
    }
}

impl Decode for erly_symbols::Port {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        term.raw()
            .as_port()
            .map(|port| port.inner().clone())
            .ok_or(ConvError::WrongType { expected: "port" })
    }
}

impl Encode for erly_symbols::Port {
    fn encode(&self, builder: &mut TermBuilder) {
        builder.produce(Term::port(dreamvm_term::Port::new(self.clone())));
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
// The 128-bit targets (v0.8 B2 bignums): the term repr is already arbitrary-
// precision, so these route through the SAME `narrow_int` (from the smallint
// band) / `ToPrimitive` (from a true bignum) path as the word-width scalars.
// Encode via `Term::bigint`, which demotes back to an immediate when the value
// fits i61 -- so `1i128` still lands as a smallint, `i128::MAX` as a bignum.
impl_int!(i128, "i128", to_i128, |s| Term::bigint(
    num_bigint::BigInt::from(s)
));
impl_int!(u128, "u128", to_u128, |s| Term::bigint(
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

// --- owned binary + string (allocate; not part of the zero-alloc set) ------
//
// A binary decodes OWNED as [`Bytes`], not `Vec<u8>`: `Vec<T>` is the proper-
// list container (see below), so the byte-buffer type must be distinct
// (the serde `ByteBuf` split). `String` decodes a UTF-8 binary -- Elixir text
// is a binary, so this convention is unchanged from B1.

/// An owned byte buffer that decodes from / encodes to a BEAM **binary**
/// (`<<...>>`).
///
/// **Reach for `Bytes` (or `&[u8]`) for binary data.** It is the owned
/// counterpart of the borrowed [`&[u8]`](DecodeRef), and distinct from
/// `Vec<u8>` -- which is the proper-LIST container (`[b0, b1, ...]`), so
/// encoding a byte buffer as `Vec<u8>` yields a bloated list of integers, not
/// a binary (the quiet footgun the reserved lint `DVM-L050` targets). This is
/// the same split the Rust ecosystem draws with `serde_bytes::ByteBuf`: a
/// vector of bytes is a sequence, a binary is its own type. `Bytes` also
/// carries the encode-side owned handoff: its [`encode_owned`](Encode::encode_owned)
/// MOVES the buffer into the term arena with no intermediate copy.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Bytes(pub Vec<u8>);

impl Bytes {
    /// View the bytes as a slice.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
    /// Consume into the underlying `Vec<u8>`.
    #[inline]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for Bytes {
    #[inline]
    fn from(v: Vec<u8>) -> Self {
        Bytes(v)
    }
}
impl From<Bytes> for Vec<u8> {
    #[inline]
    fn from(b: Bytes) -> Self {
        b.0
    }
}
impl std::ops::Deref for Bytes {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}
impl AsRef<[u8]> for Bytes {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Decode for Bytes {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        t.raw()
            .as_binary()
            .map(|b| Bytes(b.to_vec()))
            .ok_or(ConvError::WrongType { expected: "binary" })
    }
}

impl Encode for Bytes {
    /// `&self`: copies the buffer into the term arena (one visible, unavoidable
    /// transfer -- the byte data must land on the term heap).
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::binary(self.0.clone()))
    }

    /// By value: MOVES the buffer into the term arena, eliding the `&self`
    /// clone (the encode-legibility win). `send`/`reply`/`call` drive this when
    /// they own the payload.
    #[inline]
    fn encode_owned(self, b: &mut TermBuilder) {
        b.produce(Term::binary(self.0))
    }
}

impl Decode for String {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        <&str>::decode_ref(t).map(str::to_owned)
    }
}

impl Encode for String {
    /// `&self`: copies the bytes into the term arena (see [`Bytes`]).
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::binary(self.as_bytes().to_vec()))
    }

    /// By value: MOVES the string's buffer into the term arena via
    /// `into_bytes`, eliding the `&self` copy.
    #[inline]
    fn encode_owned(self, b: &mut TermBuilder) {
        b.produce(Term::binary(self.into_bytes()))
    }
}

// --- arbitrary-precision integers (v0.8 B2) --------------------------------
//
// `i128`/`u128` route through the fixed-width `impl_int!` macro above; the
// unbounded `BigInt` target is hand-written. All three read either integer
// repr (immediate smallint or boxed bignum). `BigInt` is `Decode`-only (it
// allocates -- like `String`, borrowing does not apply), so a `DecodeRef`
// struct cannot carry a `BigInt` field, which the trait bound reports.

impl Decode for BigInt {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        match t.raw().view() {
            ReprView::Int(i) => Ok(BigInt::from(i)),
            ReprView::BigInt(b) => Ok(b.clone()),
            _ => Err(ConvError::WrongType {
                expected: "integer",
            }),
        }
    }
}

impl Encode for BigInt {
    /// Encodes through `Term::bigint`, which demotes to an immediate smallint
    /// when the value fits i61 (so `BigInt::from(5)` and `Term::int(5)` produce
    /// the same canonical term).
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        b.produce(Term::bigint(self.clone()))
    }
}

// --- containers (v0.8 B2 -- the demo-blocking build) -----------------------
//
// DecodeRef is deliberately NOT implemented for `Vec<T>`, the maps, or the
// bignum targets: they own their output by construction (a fresh collection /
// heap integer), so there is no term backing to borrow -- the honest borrow
// is at the ELEMENT (`Vec<&str>` decodes each `&str` zero-copy). Tuples and
// `Option` DO borrow (their shape is fixed, no owning collection), so they
// carry a DecodeRef impl.

/// `Vec<T>` <-> a proper Erlang list (`[e0, e1, ...]`). Decode walks the cons
/// spine ITERATIVELY (no native recursion, so a 10M-element list cannot blow
/// the Rust stack); encode builds the spine. A byte vector is a LIST of small
/// integers, NOT a binary -- decode a binary as [`Bytes`] / `&[u8]`.
impl<T: Decode> Decode for Vec<T> {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        let head = t.raw();
        let mut cursor: &Term = head;
        let mut out = Vec::new();
        loop {
            match cursor.view() {
                ReprView::Nil => return Ok(out),
                ReprView::Cons(h, tail) => {
                    out.push(T::decode(TermRef::new(h))?);
                    cursor = tail;
                }
                // A non-nil, non-cons term. If we never advanced past the head
                // it was not a list at all; otherwise the proper-list spine
                // ended in an improper tail -- rejected, never truncated (B6).
                _ => {
                    return Err(if std::ptr::eq(cursor, head) {
                        ConvError::WrongType { expected: "list" }
                    } else {
                        ConvError::ImproperList
                    });
                }
            }
        }
    }
}

/// Encode `Vec<T>` as a proper list.
///
/// **FOOTGUN (`Vec<u8>`):** this encodes a byte vector as a LIST of small
/// integers (`[104, 105, ...]`) -- one cons cell per byte -- NOT a binary.
/// That is correct by the container rule but almost never what a byte buffer
/// wants, and it fails *quietly-badly* (a valid but wrong-shaped, bloated
/// term) rather than loudly. For binary data reach for [`Bytes`] (owned) or
/// `&[u8]` (borrowed). Reserved lint: `DVM-L050` (`13-lints.md`).
impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, b: &mut TermBuilder) {
        // Build tail-first so the resulting cons spine is in element order.
        let mut list = Term::nil();
        for elem in self.iter().rev() {
            list = Term::cons(encode_to_term(elem), list);
        }
        b.produce(list)
    }

    fn encode_owned(self, b: &mut TermBuilder) {
        let mut list = Term::nil();
        for elem in self.into_iter().rev() {
            list = Term::cons(encode_owned_to_term(elem), list);
        }
        b.produce(list)
    }
}

/// Tuples `(A,)`..`(A, .., H)` <-> Erlang tuples `{A}`..`{A, .., H}` of the
/// same arity. Decode requires the EXACT arity (a tuple slot cannot be
/// omitted, unlike a map field). A tuple borrows where its elements do, so it
/// carries `DecodeRef` alongside `Decode`.
macro_rules! impl_tuple {
    ($arity:literal; $($t:ident $idx:tt),+) => {
        impl<$($t: Decode),+> Decode for ($($t,)+) {
            fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
                let elems = t.raw().as_tuple().ok_or(ConvError::WrongType { expected: "tuple" })?;
                if elems.len() != $arity {
                    return Err(ConvError::WrongType { expected: "tuple" });
                }
                Ok(( $( $t::decode(TermRef::new(&elems[$idx]))?, )+ ))
            }
        }
        impl<'a, $($t: DecodeRef<'a>),+> DecodeRef<'a> for ($($t,)+) {
            fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
                let elems = t.raw().as_tuple().ok_or(ConvError::WrongType { expected: "tuple" })?;
                if elems.len() != $arity {
                    return Err(ConvError::WrongType { expected: "tuple" });
                }
                Ok(( $( $t::decode_ref(TermRef::new(&elems[$idx]))?, )+ ))
            }
        }
        impl<$($t: Encode),+> Encode for ($($t,)+) {
            fn encode(&self, b: &mut TermBuilder) {
                b.produce(Term::tuple(::std::vec![ $( encode_to_term(&self.$idx) ),+ ]))
            }

            fn encode_owned(self, b: &mut TermBuilder) {
                b.produce(Term::tuple(::std::vec![ $( encode_owned_to_term(self.$idx) ),+ ]))
            }
        }
    };
}
impl_tuple!(1; A 0);
impl_tuple!(2; A 0, B 1);
impl_tuple!(3; A 0, B 1, C 2);
impl_tuple!(4; A 0, B 1, C 2, D 3);
impl_tuple!(5; A 0, B 1, C 2, D 3, E 4);
impl_tuple!(6; A 0, B 1, C 2, D 3, E 4, F 5);
impl_tuple!(7; A 0, B 1, C 2, D 3, E 4, F 5, G 6);
impl_tuple!(8; A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

/// Content-compare a term's atom name (borrowing, no atom-table interaction).
#[inline]
fn is_nil_atom(t: &Term) -> bool {
    t.as_atom()
        .map(|a| a.atom().as_str() == "nil")
        .unwrap_or(false)
}

/// `Option<T>` (the BARE-VALUE container impl): `None` <-> the atom `nil`,
/// `Some(v)` <-> `v`'s own encoding. The `nil` convention matches Elixir --
/// Elixir's `nil` IS the atom `nil`, so an Elixir `nil` round-trips through
/// `None`.
///
/// This is distinct from a derived struct FIELD `Option<T>`, which is the
/// absent-KEY field-addition mechanism the derive handles (an absent map key
/// -> `None`, `None` -> key OMITTED); that path is intentionally NOT routed
/// through this container impl (`10-increments.md` B2 guard). A `Some` holding
/// a value that is itself the atom `nil` is the one ambiguous case -- avoid
/// `Option<Atom>` over an atom that may be `nil`.
impl<T: Decode> Decode for Option<T> {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        if is_nil_atom(t.raw()) {
            Ok(None)
        } else {
            Ok(Some(T::decode(t)?))
        }
    }
}

impl<'a, T: DecodeRef<'a>> DecodeRef<'a> for Option<T> {
    #[inline]
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        if is_nil_atom(t.raw()) {
            Ok(None)
        } else {
            Ok(Some(T::decode_ref(t)?))
        }
    }
}

impl<T: Encode> Encode for Option<T> {
    #[inline]
    fn encode(&self, b: &mut TermBuilder) {
        match self {
            Some(v) => v.encode(b),
            None => b.produce(nil_atom()),
        }
    }
    #[inline]
    fn encode_owned(self, b: &mut TermBuilder) {
        match self {
            Some(v) => v.encode_owned(b),
            None => b.produce(nil_atom()),
        }
    }
}

/// The `nil` atom (first-party name -> untabled; bounded by the type).
#[inline]
fn nil_atom() -> Term {
    Term::atom(erly_symbols::Atom::known("nil"))
}

/// Walk a map term's key/value pairs (both the small sorted-map and large HAMT
/// reprs), calling `f` per pair; a non-map term is `WrongType`.
#[inline]
fn walk_map_pairs(
    t: TermRef<'_>,
    mut f: impl FnMut(&Term, &Term) -> Result<(), ConvError>,
) -> Result<(), ConvError> {
    match t.raw().view() {
        ReprView::Map(sm) => {
            for (k, v) in sm.as_slice() {
                f(k, v)?;
            }
            Ok(())
        }
        ReprView::HamtMap(h) => {
            for (k, v) in h.iter() {
                f(k, v)?;
            }
            Ok(())
        }
        _ => Err(ConvError::WrongType { expected: "map" }),
    }
}

/// `HashMap<K, V>` <-> an Erlang map. Keys are DATA decoded via `Decode` (any
/// term, not just atoms -- distinct from a struct's atom field names), so a
/// map with `{X, Y}`-tuple keys decodes to `HashMap<(A, B), V>`. Encode builds
/// the map through `map_from_pairs` (canonical sorted order, last value wins).
impl<K: Decode + Eq + Hash, V: Decode> Decode for HashMap<K, V> {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        let mut out = HashMap::new();
        walk_map_pairs(t, |k, v| {
            out.insert(K::decode(TermRef::new(k))?, V::decode(TermRef::new(v))?);
            Ok(())
        })?;
        Ok(out)
    }
}

impl<K: Encode, V: Encode> Encode for HashMap<K, V> {
    fn encode(&self, b: &mut TermBuilder) {
        let pairs = self
            .iter()
            .map(|(k, v)| (encode_to_term(k), encode_to_term(v)))
            .collect();
        b.produce(Term::map_from_pairs(pairs))
    }

    fn encode_owned(self, b: &mut TermBuilder) {
        let pairs = self
            .into_iter()
            .map(|(k, v)| (encode_owned_to_term(k), encode_owned_to_term(v)))
            .collect();
        b.produce(Term::map_from_pairs(pairs))
    }
}

/// `BTreeMap<K, V>` <-> an Erlang map (the ordered-key sibling of the
/// `HashMap` impl; same wire shape).
impl<K: Decode + Ord, V: Decode> Decode for BTreeMap<K, V> {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        let mut out = BTreeMap::new();
        walk_map_pairs(t, |k, v| {
            out.insert(K::decode(TermRef::new(k))?, V::decode(TermRef::new(v))?);
            Ok(())
        })?;
        Ok(out)
    }
}

impl<K: Encode, V: Encode> Encode for BTreeMap<K, V> {
    fn encode(&self, b: &mut TermBuilder) {
        let pairs = self
            .iter()
            .map(|(k, v)| (encode_to_term(k), encode_to_term(v)))
            .collect();
        b.produce(Term::map_from_pairs(pairs))
    }

    fn encode_owned(self, b: &mut TermBuilder) {
        let pairs = self
            .into_iter()
            .map(|(k, v)| (encode_owned_to_term(k), encode_owned_to_term(v)))
            .collect();
        b.produce(Term::map_from_pairs(pairs))
    }
}

// --- iodata (v0.8 B2, decode-only) -----------------------------------------

/// An `iodata` decode target: a flattened byte buffer accepting a binary, a
/// charlist, or an arbitrarily nested iolist -- the shape Elixir passes
/// constantly.
///
/// `iolist()` per the OTP type spec
/// (`erts/doc`: `maybe_improper_list(byte() | binary() | iolist(), binary() |
/// [])`) PERMITS a binary tail: `[<<"a">> | <<"b">>]` is valid iodata. A
/// non-binary improper tail (e.g. `[1 | 2]`), an integer outside `0..=255`, or
/// any other element type is rejected as `WrongType { expected: "iodata" }` --
/// matching the `badarg` a C NIF's `enif_inspect_iolist_as_binary` returns.
/// Decode-only at B2 (the iovec ENCODE path is deferred to the refc-binary
/// work, `02-terms-and-codec.md` "Term services").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct IoData(pub Vec<u8>);

impl IoData {
    /// The flattened bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
    /// Consume into the flattened `Vec<u8>`.
    #[inline]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl Decode for IoData {
    #[inline]
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        let mut out = Vec::new();
        append_iodata(t.raw(), &mut out)?;
        Ok(IoData(out))
    }
}

/// Flatten `iodata` into `out`. Iterative with an explicit work-stack of list
/// cursors, so a deeply NESTED iolist (`[[[...]]]`) grows the heap stack, never
/// the native call stack -- the same bounded-traversal discipline the VM's own
/// iolist BIFs follow.
fn append_iodata(term: &Term, out: &mut Vec<u8>) -> Result<(), ConvError> {
    // Top level: a bare binary is iodata; otherwise it must be a list.
    match term.view() {
        ReprView::Binary(bytes) => {
            out.extend_from_slice(bytes);
            return Ok(());
        }
        ReprView::Nil | ReprView::Cons(_, _) => {}
        _ => return Err(ConvError::WrongType { expected: "iodata" }),
    }
    // Each stack entry is a term still to be walked as a list spine. Popping
    // resumes a deferred tail after its sibling head subtree has drained, so
    // bytes land in list order.
    let mut stack: Vec<&Term> = vec![term];
    while let Some(mut cursor) = stack.pop() {
        loop {
            match cursor.view() {
                ReprView::Nil => break,
                // A binary in TAIL position is a permitted improper iolist tail.
                ReprView::Binary(bytes) => {
                    out.extend_from_slice(bytes);
                    break;
                }
                ReprView::Cons(head, tail) => {
                    match head.view() {
                        ReprView::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
                        ReprView::Binary(bytes) => out.extend_from_slice(bytes),
                        // A nested iolist element: defer this tail, descend.
                        ReprView::Nil | ReprView::Cons(_, _) => {
                            stack.push(tail);
                            cursor = head;
                            continue;
                        }
                        _ => return Err(ConvError::WrongType { expected: "iodata" }),
                    }
                    cursor = tail;
                }
                // A non-binary, non-nil tail is an invalid (truncating) improper
                // iolist -- rejected, matching OTP's badarg.
                _ => return Err(ConvError::WrongType { expected: "iodata" }),
            }
        }
    }
    Ok(())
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

    /// Re-exported for `#[resource]` when the macro comes through a facade.
    pub use dreamvm_resources as resources;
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

    /// Encode an owned value to a bare term, preserving owned handoff through
    /// derive-generated containers.
    #[inline]
    pub fn encode_owned<T: Encode>(v: T) -> Term {
        super::encode_owned_to_term(v)
    }

    // --- inspect sentinels (E3) ---

    /// The `'$redacted'` field sentinel (emitted by the `Inspect` derive for an
    /// `#[inspect(redact)]` field).
    #[inline]
    pub fn redacted() -> Term {
        atom("$redacted")
    }

    /// The `'$opaque'` fallback sentinel: a process state that does not derive
    /// `Inspect` renders as this atom at the get_state boundary (the default of
    /// the service's `inspect_state` render hook).
    #[inline]
    pub fn opaque() -> Term {
        atom("$opaque")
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
