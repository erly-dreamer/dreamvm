//! A `rustler`-named drop-in shim: an unmodified Rustler NIF crate compiles and
//! runs on DREAM.
//!
//! This crate deliberately takes the package name `rustler` so a Cargo
//! `[patch.crates-io] rustler = { path = ... }` on a DREAM build redirects an
//! unmodified `rustler`-dependent crate here. The macros ([`nif`], [`init`])
//! lower Rustler authoring to DREAM's `#[bif]`, and the types are
//! `repr(transparent)` wrappers over DREAM's codec, so the *same* native source
//! runs on stock BEAM and on DREAM -- the dual-run adoption path.
//!
//! Scope is the Rustler common performance-NIF profile. The long tail --
//! `ResourceArc`/resources, `OwnedEnv` / arbitrary-thread send, dirty
//! cancellation semantics, and the C `erl_nif` ABI -- is an explicit non-goal
//! (ADR 0025); source that uses it gets a clear compile error, not silent
//! misbehaviour.
//!
//! One substrate, two doors: the machinery is DREAM's `#[bif]`; this crate is
//! that machinery wearing Rustler's names. All lowering is compile-time with no
//! runtime cost, and dispatch is unchanged.

use std::ops::Deref;

pub use dreamvm_rustler_macros::{init, nif};
pub use dreamvm_term::Term;

/// A borrowed BEAM binary -- Rustler's `Binary<'a>`.
///
/// Zero-copy: it aliases the argument term's byte backing, exactly like
/// `rustler::Binary`. The visible lifetime makes `#[bif]` decode it as a
/// borrowed argument (via [`DecodeRef`](dreamvm_nif::DecodeRef)), so the term's
/// storage is never copied. Derefs to `[u8]`, so `binary.iter()`,
/// `binary.len()`, indexing, and slice methods work unchanged.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Binary<'a>(&'a [u8]);

impl<'a> Binary<'a> {
    /// The underlying byte slice (aliasing the term backing).
    #[inline]
    pub fn as_slice(&self) -> &'a [u8] {
        self.0
    }
}

impl Deref for Binary<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.0
    }
}

impl<'term, 'borrow> dreamvm_nif::DecodeRef<'term> for Binary<'borrow>
where
    'term: 'borrow,
{
    #[inline]
    fn decode_ref(term: dreamvm_nif::TermRef<'term>) -> Result<Self, dreamvm_nif::ConvError> {
        <&[u8] as dreamvm_nif::DecodeRef<'term>>::decode_ref(term).map(Binary)
    }
}

/// An owned BEAM binary -- Rustler's `OwnedBinary` / owned `Binary`.
///
/// Encodes as a BEAM binary. A `Vec<u8>` in DREAM's codec is a *list* of
/// integers, not a binary, so owned binary data must go through this type (it
/// wraps DREAM's [`Bytes`](dreamvm_nif::Bytes)).
pub struct OwnedBinary(dreamvm_nif::Bytes);

impl OwnedBinary {
    /// Take ownership of `bytes` as a BEAM binary.
    #[inline]
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        OwnedBinary(dreamvm_nif::Bytes::from(bytes))
    }

    /// Copy a slice into an owned BEAM binary.
    #[inline]
    pub fn from_slice(bytes: &[u8]) -> Self {
        OwnedBinary(dreamvm_nif::Bytes::from(bytes.to_vec()))
    }

    /// View the bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl dreamvm_nif::Encode for OwnedBinary {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }

    #[inline]
    fn encode_owned(self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode_owned(builder);
    }
}

/// A NIF result -- Rustler's `NifResult<T> = Result<T, Error>`.
///
/// `#[bif]`'s error arm is `.into()`-converted, and [`Error`] implements
/// `From<Error> for Exception`, so a `NifResult` (or any `Result<T, E>` with
/// `E: Into<Exception>`) flows straight through the lowering.
pub type NifResult<T> = Result<T, Error>;

/// Rustler's `Error` -- the ways a NIF signals failure.
///
/// The **raise** variants map faithfully onto DREAM's
/// [`Exception`](dreamvm_error::Exception):
///
/// - `BadArg` -> `error:badarg`.
/// - `RaiseAtom(name)` -> raises the atom (`error:name`).
/// - `RaiseTerm(term)` -> raises the encoded term (`error:Term`).
///
/// The two **return** variants are a documented divergence. In stock Rustler,
/// `Error::Atom(name)` makes the NIF *return* the atom and `Error::Term(t)`
/// makes it *return* `{error, t}` (a non-exception value). DREAM lowers a
/// `Result` error arm to a raise, so it cannot return from `Err`. Rather than
/// silently turn a return into a raise, the shim raises a **loud, self-labelled**
/// `error:{rustler_shim_return_error, Value}` so a suite run on DREAM sees the
/// difference immediately instead of a quiet behavioural change. A NIF that
/// needs the return convention should return `Ok({error, reason})` explicitly,
/// which is byte-identical on both runtimes. Full fidelity would need the
/// `Err`-arm to be able to produce a return, a macro-level change tracked
/// separately.
///
/// `RaiseTerm`/`Term` carry a boxed DREAM [`Encode`](dreamvm_nif::Encode) value
/// (env-free, builder-based) rather than Rustler's env-threaded `Encoder`; the
/// primitive/`String`/`Vec`/tuple/`Bytes` encoders all satisfy it.
pub enum Error {
    /// The NIF was called with the wrong number or type of arguments.
    BadArg,
    /// Return the atom `name` from the NIF (a return convention). See the type
    /// note: DREAM raises this loudly instead of returning it.
    Atom(&'static str),
    /// Raise the atom `name` as an exception.
    RaiseAtom(&'static str),
    /// Raise the encoded term as an exception.
    RaiseTerm(Box<dyn dreamvm_nif::Encode>),
    /// Return `{error, term}` from the NIF (a return convention). See the type
    /// note: DREAM raises this loudly instead of returning it.
    Term(Box<dyn dreamvm_nif::Encode>),
}

impl From<Error> for dreamvm_error::Exception {
    fn from(error: Error) -> Self {
        use dreamvm_error::Exception;
        let atom = |s: &str| {
            Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("Error atom name"))
        };
        match error {
            Error::BadArg => Exception::badarg(),
            Error::RaiseAtom(name) => Exception::error(atom(name)),
            Error::RaiseTerm(term) => Exception::error(dreamvm_nif::encode_to_term(&*term)),
            // Return-shaped in Rustler; raised loudly here (see the type note).
            Error::Atom(name) => Exception::error(Term::tuple(vec![
                atom("rustler_shim_return_error"),
                atom(name),
            ])),
            Error::Term(term) => Exception::error(Term::tuple(vec![
                atom("rustler_shim_return_error"),
                Term::tuple(vec![atom("error"), dreamvm_nif::encode_to_term(&*term)]),
            ])),
        }
    }
}

// Follow-up surface (task 29, none needed by the common performance profile the
// ported NIFs use): `Env<'a>` / call-scoped verbs over DREAM's `EnvOps`; the
// env-threaded `Encoder`/`Decoder` traits for custom struct (de)coding; `Atom`.
// See the crate scope doc.

/// Hidden runtime re-exports the lowered `#[bif]` routes through.
///
/// A Rustler crate depends only on `rustler`, so `#[bif]`'s facade rewrite
/// cannot name DREAM's component crates directly; it rewrites generated paths
/// to `::rustler::__private::<alias>`. The alias set mirrors `dreamvm-native`'s
/// facade for the plain-BIF surface that `#[nif]` produces, plus the `bif`
/// attribute the `#[nif]` expansion references by path.
#[doc(hidden)]
pub mod __private {
    pub use dreamvm_bif_macro::bif;
    pub use dreamvm_bif_traits as bif_traits;
    // `init!` submits a `ModuleNifInterception` so the wrapper's `load_nif`
    // on-load commits; the shim reaches the registry so a rustler crate that
    // depends only on `rustler` still registers it.
    pub use dreamvm_code_server as code_server;
    pub use dreamvm_error as error;
    pub use dreamvm_nif as nif;
    pub use dreamvm_term as term;
    pub use erly_symbols as symbols;
    pub use inventory;
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_error::Exception;

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    #[test]
    fn badarg_maps_to_error_badarg() {
        let exc: Exception = Error::BadArg.into();
        assert_eq!(exc.value, atom("badarg"));
    }

    #[test]
    fn raise_atom_raises_the_named_atom() {
        let exc: Exception = Error::RaiseAtom("boom").into();
        assert_eq!(exc.value, atom("boom"));
    }

    #[test]
    fn raise_term_raises_the_encoded_value() {
        let exc: Exception = Error::RaiseTerm(Box::new(42_i64)).into();
        assert_eq!(exc.value, dreamvm_nif::encode_to_term(&42_i64));
    }

    #[test]
    fn return_shaped_atom_raises_a_loud_labelled_error() {
        // Rustler *returns* the atom; DREAM cannot return from an Err arm, so it
        // raises a self-labelled error instead of diverging silently.
        let exc: Exception = Error::Atom("not_found").into();
        let expected = Term::tuple(vec![atom("rustler_shim_return_error"), atom("not_found")]);
        assert_eq!(exc.value, expected);
    }

    #[test]
    fn return_shaped_term_wraps_the_error_tuple_loudly() {
        let exc: Exception = Error::Term(Box::new(7_i64)).into();
        let expected = Term::tuple(vec![
            atom("rustler_shim_return_error"),
            Term::tuple(vec![atom("error"), dreamvm_nif::encode_to_term(&7_i64)]),
        ]);
        assert_eq!(exc.value, expected);
    }
}
