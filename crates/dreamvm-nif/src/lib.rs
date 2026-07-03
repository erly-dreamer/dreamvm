//! `dreamvm-nif` -- the typed conversion layer of the native (NIF) boundary
//! (ADR 0025, NIF-2).
//!
//! Two traits move values across the Rust <-> [`Term`] seam:
//!
//! - [`FromTerm`] -- decode a Rust value out of a borrowed `Term`.
//! - [`IntoTerm`] -- encode a Rust value into a `Term`.
//!
//! plus `#[derive(FromTerm, IntoTerm)]` (the `derive` feature, on by default)
//! for structs and enums.
//!
//! ## Both directions are `Env`-free
//!
//! Decode reads a `Term` that already exists in the VM and (for the borrowing
//! set) aliases its byte backing; it allocates nothing and mutates no process
//! state, so it takes a plain `&Term`. Encode builds terms through the ambient
//! per-slot thread-local arena (`Term::tuple`/`int`/`binary`/... take no heap
//! argument), so it is `fn into_term(self) -> Term` with no `Env`/heap
//! parameter. Neither trait names `Env`, `BifProcess`, or the process tier;
//! the crate sits at the foundation, above `dreamvm-term` only.
//!
//! ## Decode is atom-table-free (the atom-safety invariant)
//!
//! The NIF-2 invariant is: the conversion layer never creates atoms from
//! decoded input; an unknown atom decodes to `badarg`, so untrusted input
//! cannot grow the atom table. In DREAM this is structurally impossible to
//! violate here: `erly_symbols::Atom` is an `Arc<str>` with content-based
//! equality (the atom-table index is a dispatch accelerator, not identity), so
//! an atom-typed decode compares atoms **by string content** -- it touches
//! neither the atom table nor any interner. An unknown incoming atom matches
//! nothing and yields [`TermError`]. Encode constructs atoms from first-party
//! names (`Atom::known`), which are untabled and bounded by the type, not by
//! input.
//!
//! ## The arena precondition for `IntoTerm`
//!
//! `into_term` allocates through the per-thread term arena / cons pool, so it
//! must run on a thread that has one: every scheduler slot, and -- for tests --
//! any thread (the pool lazy-initialises per thread). A `.beam`-level dogfood
//! runs it under a real slot via the merged `dreamvm-test` `Vm::headless`
//! facade.

use dreamvm_term::{ReprView, Term};

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{FromTerm, IntoTerm};

// NIF-3: the resource surface is part of the public NIF-author prelude. Re-export
// it here so an author writes `use dreamvm_nif::{Resource, resource, OnOwnerDown};`.
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::resource;
pub use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceState, resource_info_all,
    resource_info_one,
};
pub use dreamvm_term::ResourceRef;

/// Decode a Rust value out of a borrowed [`Term`].
///
/// `'a` is the term's borrow. A borrowing impl (`&'a [u8]` / `&'a str`) aliases
/// the term's byte backing with **zero copy**; an owned impl ignores the
/// lifetime. Decode is pure: it reads the term, allocates nothing (borrows) or
/// only the owned value, and never grows the atom table.
pub trait FromTerm<'a>: Sized {
    /// Decode `term`, or report why it did not match this type.
    fn from_term(term: &'a Term) -> Result<Self, TermError>;
}

/// Encode a Rust value into a [`Term`] through the ambient per-slot arena.
///
/// No heap / `Env` argument: the `Term` constructors use the thread-local arena
/// of the executing scheduler slot. See the crate-level "arena precondition".
pub trait IntoTerm {
    /// Encode `self` into a term.
    fn into_term(self) -> Term;
}

/// Why a [`FromTerm`] decode failed.
///
/// Rich and testable so a decode test can assert on the shape; folds to
/// `error:badarg` at the BIF boundary via [`From<TermError>`] for
/// [`dreamvm_error::Exception`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermError {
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

impl std::fmt::Display for TermError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TermError::WrongType { expected } => write!(f, "expected {expected}"),
            TermError::IntRange { target } => write!(f, "integer out of range for {target}"),
            TermError::Utf8 => f.write_str("binary is not valid UTF-8"),
            TermError::MissingKey { key } => write!(f, "missing key {key}"),
            TermError::UnknownVariant => f.write_str("no variant matched the tag atom"),
            TermError::NonAtomKey => f.write_str("map key is not an atom"),
        }
    }
}

impl std::error::Error for TermError {}

impl From<TermError> for dreamvm_error::Exception {
    /// Every decode failure surfaces to Erlang as `error:badarg` -- the same
    /// contract a C NIF's `enif_get_*` failure produces. Built via
    /// `badarg_no_interner` so the conversion path needs no atom interner.
    fn from(_e: TermError) -> Self {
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
fn narrow_int<T: TryFrom<i64>>(i: i64, target: &'static str) -> Result<T, TermError> {
    T::try_from(i).map_err(|_| TermError::IntRange { target })
}

macro_rules! impl_int {
    ($t:ty, $expected:literal, $to_big:ident, |$s:ident| $enc:expr) => {
        impl<'a> FromTerm<'a> for $t {
            #[inline]
            fn from_term(term: &'a Term) -> Result<Self, TermError> {
                match term.view() {
                    ReprView::Int(i) => narrow_int::<$t>(i, $expected),
                    ReprView::BigInt(b) => num_traits::ToPrimitive::$to_big(b)
                        .ok_or(TermError::IntRange { target: $expected }),
                    _ => Err(TermError::WrongType {
                        expected: "integer",
                    }),
                }
            }
        }

        impl IntoTerm for $t {
            #[inline]
            fn into_term(self) -> Term {
                let $s = self;
                $enc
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

impl<'a> FromTerm<'a> for bool {
    /// Decodes the atoms `true`/`false` by **string content** -- the
    /// atom-safety pattern: no atom-table lookup, no interner, unknown atom ->
    /// `WrongType`.
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        let atom = term.as_atom().ok_or(TermError::WrongType {
            expected: "boolean",
        })?;
        match atom.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(TermError::WrongType {
                expected: "boolean",
            }),
        }
    }
}

impl IntoTerm for bool {
    #[inline]
    fn into_term(self) -> Term {
        // First-party name -> untabled atom; bounded by the type, not by input.
        Term::atom(erly_symbols::Atom::known(if self {
            "true"
        } else {
            "false"
        }))
    }
}

impl<'a> FromTerm<'a> for f64 {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        term.as_float()
            .ok_or(TermError::WrongType { expected: "float" })
    }
}

impl IntoTerm for f64 {
    #[inline]
    fn into_term(self) -> Term {
        Term::float(self)
    }
}

impl<'a> FromTerm<'a> for f32 {
    /// Decodes a BEAM float (always f64) and narrows. Documented lossy: values
    /// outside f32's range become +/-inf, matching a plain `as f32` cast.
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        term.as_float()
            .map(|v| v as f32)
            .ok_or(TermError::WrongType { expected: "float" })
    }
}

impl IntoTerm for f32 {
    #[inline]
    fn into_term(self) -> Term {
        Term::float(f64::from(self))
    }
}

/// An atom decodes to / encodes from the canonical `erly_symbols::Atom`
/// (`Arc<str>`). Decode **clones** the existing content-addressed atom -- it
/// does not intern, so it cannot grow the atom table.
impl<'a> FromTerm<'a> for erly_symbols::Atom {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        term.as_atom()
            .map(|a| a.atom().clone())
            .ok_or(TermError::WrongType { expected: "atom" })
    }
}

impl IntoTerm for erly_symbols::Atom {
    #[inline]
    fn into_term(self) -> Term {
        Term::atom(self)
    }
}

// --- the zero-copy borrowing set -------------------------------------------

impl<'a> FromTerm<'a> for &'a [u8] {
    /// **Zero-copy**: aliases the term's byte backing. A sub-byte (non
    /// byte-aligned) bitstring or a non-binary term is `WrongType`.
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        term.as_binary()
            .ok_or(TermError::WrongType { expected: "binary" })
    }
}

impl IntoTerm for &[u8] {
    #[inline]
    fn into_term(self) -> Term {
        // Encode copies into the arena binary; the zero-alloc guarantee is a
        // decode-side property of the borrowing set.
        Term::binary(self.to_vec())
    }
}

impl<'a> FromTerm<'a> for &'a str {
    /// **Zero-copy**: aliases the term's byte backing, then validates UTF-8
    /// (invalid -> `Utf8`).
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        let bytes = term
            .as_binary()
            .ok_or(TermError::WrongType { expected: "binary" })?;
        std::str::from_utf8(bytes).map_err(|_| TermError::Utf8)
    }
}

impl IntoTerm for &str {
    #[inline]
    fn into_term(self) -> Term {
        Term::binary(self.as_bytes().to_vec())
    }
}

// --- owned counterparts (allocate; not part of the zero-alloc set) ---------

impl<'a> FromTerm<'a> for Vec<u8> {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        term.as_binary()
            .map(<[u8]>::to_vec)
            .ok_or(TermError::WrongType { expected: "binary" })
    }
}

impl IntoTerm for Vec<u8> {
    #[inline]
    fn into_term(self) -> Term {
        Term::binary(self)
    }
}

impl<'a> FromTerm<'a> for String {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        <&str>::from_term(term).map(str::to_owned)
    }
}

impl IntoTerm for String {
    #[inline]
    fn into_term(self) -> Term {
        Term::binary(self.into_bytes())
    }
}

// --- resource handles (NIF-3) ----------------------------------------------

/// Decode a typed [`Resource<T>`] out of a resource term (`enif_get_resource`
/// analog). Fails with `WrongType` if the term is not a resource, or if its
/// backing type is not `Resource<T>` for this `T` (see
/// `Resource::from_resource_ref` for the custom-`ErasedResource` caveat).
///
/// The returned handle shares the term's allocation; it is not a copy. The
/// `'a` borrow is unused (the handle is owned, ref-counted).
impl<'a, T: ResourceState> FromTerm<'a> for Resource<T> {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        let rref = term.as_resource().ok_or(TermError::WrongType {
            expected: "resource",
        })?;
        Resource::from_resource_ref(rref).map_err(|_| TermError::WrongType {
            expected: "resource",
        })
    }
}

/// Encode a [`Resource<T>`] into an opaque resource term (`enif_make_resource`
/// analog). The term shares the handle's allocation; when the last term / handle
/// is collected the resource is dropped (or force-closed by the GC hook first).
impl<T: ResourceState> IntoTerm for Resource<T> {
    #[inline]
    fn into_term(self) -> Term {
        Term::resource(self.as_resource_ref())
    }
}

/// Runtime helpers the `#[derive(FromTerm, IntoTerm)]` expansion calls. Not a
/// stable API -- the derive is the only intended caller, so a user crate needs
/// only `dreamvm-nif` as a dependency (not `dreamvm-term`). Hidden from docs.
#[doc(hidden)]
pub mod __private {
    use super::{FromTerm, IntoTerm, TermError};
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

    #[inline]
    pub fn encode<T: IntoTerm>(v: T) -> Term {
        v.into_term()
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

    /// Decode a required map field.
    #[inline]
    pub fn map_field<'a, T: FromTerm<'a>>(
        map: &'a Term,
        name: &'static str,
    ) -> Result<T, TermError> {
        let v = map_get(map, name).ok_or(TermError::MissingKey { key: name })?;
        T::from_term(v)
    }

    /// Decode a map field, falling back to `Default` when the key is absent
    /// (`#[term(default)]`).
    #[inline]
    pub fn map_field_or_default<'a, T: FromTerm<'a> + Default>(
        map: &'a Term,
        name: &'static str,
    ) -> Result<T, TermError> {
        match map_get(map, name) {
            Some(v) => T::from_term(v),
            None => Ok(T::default()),
        }
    }

    /// Borrow a term's tuple elements, requiring an exact arity.
    #[inline]
    pub fn tuple_of_arity(t: &Term, arity: usize) -> Result<&[Term], TermError> {
        match t.as_tuple() {
            Some(elems) if elems.len() == arity => Ok(elems),
            _ => Err(TermError::WrongType { expected: "tuple" }),
        }
    }

    /// Decode the `i`th element of a borrowed tuple slice.
    #[inline]
    pub fn elem<'a, T: FromTerm<'a>>(elems: &'a [Term], i: usize) -> Result<T, TermError> {
        T::from_term(&elems[i])
    }
}
