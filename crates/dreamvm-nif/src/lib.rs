//! `dreamvm-nif` -- the typed conversion layer of the native (NIF) boundary
//! (ADR 0025, NIF-2).
//!
//! Two traits move values across the Rust <-> [`Term`] seam:
//!
//! - [`FromTerm`] -- decode a Rust value out of a borrowed `Term`.
//! - [`IntoTerm`] -- encode a Rust value into a `Term`.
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
//! Phase-A scope: the trait surface, [`TermError`], and the reference impls
//! (`i64`, `u32`, `bool`, `f64`, `&[u8]`, `&str`). The full scalar matrix and
//! the `#[derive(FromTerm, IntoTerm)]` container macros land in Phase B; see
//! `docs/crates/dreamvm-nif.md`.

use dreamvm_term::Term;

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
/// of the executing scheduler slot. The one runtime precondition is that the
/// caller runs on such a slot (true for every BIF/NIF body and for the
/// `dreamvm-test` `Vm::headless` facade).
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

// --- reference impls: scalars ----------------------------------------------

impl<'a> FromTerm<'a> for i64 {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        term.as_int().ok_or(TermError::WrongType {
            expected: "integer",
        })
    }
}

impl IntoTerm for i64 {
    #[inline]
    fn into_term(self) -> Term {
        Term::int(self)
    }
}

impl<'a> FromTerm<'a> for u32 {
    #[inline]
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        let i = term.as_int().ok_or(TermError::WrongType {
            expected: "integer",
        })?;
        u32::try_from(i).map_err(|_| TermError::IntRange { target: "u32" })
    }
}

impl IntoTerm for u32 {
    #[inline]
    fn into_term(self) -> Term {
        Term::int(i64::from(self))
    }
}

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

// --- reference impls: the zero-copy borrowing set --------------------------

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_round_trips() {
        assert_eq!(i64::from_term(&42i64.into_term()), Ok(42));
        assert_eq!(u32::from_term(&7u32.into_term()), Ok(7));
        assert_eq!(bool::from_term(&true.into_term()), Ok(true));
        assert_eq!(bool::from_term(&false.into_term()), Ok(false));
        assert_eq!(f64::from_term(&2.5f64.into_term()), Ok(2.5));
    }

    #[test]
    fn wrong_type_is_reported_not_interned() {
        // A float term decoded as i64 fails cleanly -- and, being a non-atom,
        // exercises nothing that could grow the atom table.
        assert_eq!(
            i64::from_term(&2.5f64.into_term()),
            Err(TermError::WrongType {
                expected: "integer"
            })
        );
        // An unknown atom is NOT a boolean; the string compare simply misses.
        let other = Term::atom(erly_symbols::Atom::known("maybe"));
        assert_eq!(
            bool::from_term(&other),
            Err(TermError::WrongType {
                expected: "boolean"
            })
        );
    }

    #[test]
    fn u32_out_of_range_is_int_range() {
        let big = (u32::MAX as i64 + 1).into_term();
        assert_eq!(
            u32::from_term(&big),
            Err(TermError::IntRange { target: "u32" })
        );
        let negative = (-1i64).into_term();
        assert_eq!(
            u32::from_term(&negative),
            Err(TermError::IntRange { target: "u32" })
        );
    }

    #[test]
    fn binary_borrows_are_zero_copy_views() {
        let bin = b"hello".as_slice().into_term();
        // Decode aliases the term's backing -- same bytes, borrowed not copied.
        let view: &[u8] = <&[u8]>::from_term(&bin).unwrap();
        assert_eq!(view, b"hello");
        let s: &str = <&str>::from_term(&bin).unwrap();
        assert_eq!(s, "hello");
    }

    #[test]
    fn str_decode_rejects_invalid_utf8() {
        let bin = [0xff, 0xfe].as_slice().into_term();
        assert_eq!(<&str>::from_term(&bin), Err(TermError::Utf8));
    }

    #[test]
    fn term_error_folds_to_badarg() {
        // The BIF-boundary glue: any decode failure -> error:badarg.
        let exc: dreamvm_error::Exception = TermError::UnknownVariant.into();
        let _ = exc; // constructed without an interner; shape asserted in interp tests.
    }
}
