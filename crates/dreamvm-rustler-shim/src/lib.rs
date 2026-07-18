//! Compile a supported subset of Rustler 0.37 NIF source into a DREAM
//! application executable.
//!
//! A `dreamvm build` native-crate entry with `rustler_shim = true` patches that
//! crate's `rustler` dependency to this package. Within the supported subset,
//! the same [`nif`] functions and [`init`] declaration can therefore compile
//! against upstream Rustler on stock BEAM and against this shim on DREAM. The
//! shim lowers those declarations to DREAM native-function registrations; it
//! does not load the crate's dynamic library.
//!
//! The current subset includes ordinary primitive, binary, string, vector,
//! tuple, big-integer, atom, local-pid, and reference arguments and returns;
//! [`NifResult`]; and `Normal`, `DirtyCpu`, and `DirtyIo` scheduling. Each shim
//! type documents its own representation and compatibility details. There is
//! no blanket representation equivalence between Rustler terms and DREAM
//! terms.
//!
//! An unchanged Rustler dirty NIF has no cancellation parameter. On DREAM the
//! generated wrapper ignores DREAM's synthesized cancellation token, so the
//! body runs to completion just as it does on stock BEAM. A hand-written DREAM
//! dirty BIF can instead accept and cooperatively check a `CancelToken`.
//!
//! Rustler resources and `ResourceArc`, call-scoped `Env` operations (including
//! `rustler::schedule::consume_timeslice`), and custom codecs and derives are
//! not supported yet. They are unfinished compatibility work, not permanently
//! declined surfaces. `consume_timeslice` is a scheduler-yield operation; a
//! guessed native-function cost is not a semantic replacement for it.
//!
//! DREAM does permanently decline the general C `erl_nif` ABI and dynamic
//! `.so` loading, handleless `OwnedEnv` and arbitrary-thread send patterns,
//! and retrofitting cooperative cancellation into unchanged Rustler dirty NIF
//! bodies. Those designs require a DREAM-native port or a different process
//! boundary.

use std::ops::Deref;

pub use dreamvm_rustler_macros::{init, nif};
pub use dreamvm_term::Term;

/// An arbitrary-precision integer -- Rustler's `BigInt` (the `big_integer`
/// feature). Re-exported from `dreamvm-nif`, which already gives `num_bigint`
/// `Encode`/`Decode`, so a `BigInt` NIF argument or return works unchanged.
pub use dreamvm_nif::BigInt;

/// A local process identifier -- Rustler's `LocalPid`.
///
/// Wraps the canonical `erly_symbols::Pid` (which `dreamvm-nif` gives
/// `Encode`/`Decode`), so a pid argument or return flows through `#[bif]`.
/// `LocalPid::is_alive(env)` is an env verb and arrives with the `Env` work.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct LocalPid(erly_symbols::Pid);

impl dreamvm_nif::Encode for LocalPid {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }
}

impl dreamvm_nif::Decode for LocalPid {
    #[inline]
    fn decode(term: dreamvm_nif::TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        erly_symbols::Pid::decode(term).map(LocalPid)
    }
}

/// A BEAM reference -- Rustler's `Reference`.
///
/// Wraps the canonical `erly_symbols::Ref` (which `dreamvm-nif` gives
/// `Encode`/`Decode`). `Env::make_ref` is an env verb and arrives with the
/// `Env` work.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Reference(erly_symbols::Ref);

impl dreamvm_nif::Encode for Reference {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }
}

impl dreamvm_nif::Decode for Reference {
    #[inline]
    fn decode(term: dreamvm_nif::TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        erly_symbols::Ref::decode(term).map(Reference)
    }
}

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

    /// A zero-copy sub-binary of `length` bytes at `offset` -- Rustler's
    /// `Binary::make_subbinary`. `badarg` when the range is out of bounds. On
    /// DREAM this is a subslice, aliasing the same backing, so no `Env` is
    /// needed (unlike stock BEAM's `enif_make_sub_binary`).
    #[inline]
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Binary<'a>> {
        self.0
            .get(offset..offset.checked_add(length).ok_or(Error::BadArg)?)
            .map(Binary)
            .ok_or(Error::BadArg)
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

/// An owned, mutable BEAM binary buffer -- Rustler's `OwnedBinary`.
///
/// Encodes as a BEAM binary. A `Vec<u8>` in DREAM's codec is a *list* of
/// integers, not a binary, so owned binary data must go through this type. It
/// is backed by an owned, growable buffer so the Rustler mutation surface
/// (`new` + zeroed alloc, `as_mut_slice`, `realloc`) works; the bytes become a
/// DREAM [`Bytes`](dreamvm_nif::Bytes) at encode time.
pub struct OwnedBinary(Vec<u8>);

impl OwnedBinary {
    /// Allocate a zero-filled owned binary of `size` bytes -- Rustler's
    /// `OwnedBinary::new`. `None` only on the (practically unreachable)
    /// allocation-request overflow, matching Rustler's fallible signature.
    #[inline]
    pub fn new(size: usize) -> Option<Self> {
        Some(OwnedBinary(vec![0_u8; size]))
    }

    /// Take ownership of `bytes` as a BEAM binary.
    #[inline]
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        OwnedBinary(bytes)
    }

    /// Copy a slice into an owned BEAM binary.
    #[inline]
    pub fn from_slice(bytes: &[u8]) -> Self {
        OwnedBinary(bytes.to_vec())
    }

    /// View the bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Mutable view of the bytes -- Rustler's `OwnedBinary::as_mut_slice`.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// Resize the buffer (new bytes zero-filled) -- Rustler's
    /// `OwnedBinary::realloc`. Always succeeds on DREAM's owned buffer.
    #[inline]
    pub fn realloc(&mut self, size: usize) -> bool {
        self.0.resize(size, 0);
        true
    }

    /// Resize, always succeeding (an owned buffer never needs the copy
    /// fallback) -- Rustler's `OwnedBinary::realloc_or_copy`.
    #[inline]
    pub fn realloc_or_copy(&mut self, size: usize) {
        self.0.resize(size, 0);
    }
}

impl Deref for OwnedBinary {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl dreamvm_nif::Encode for OwnedBinary {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        dreamvm_nif::Bytes::from(self.0.clone()).encode(builder);
    }

    #[inline]
    fn encode_owned(self, builder: &mut dreamvm_nif::TermBuilder) {
        dreamvm_nif::Bytes::from(self.0).encode_owned(builder);
    }
}

/// A BEAM atom -- Rustler's `Atom`.
///
/// Wraps the canonical, env-free [`erly_symbols::Atom`], which `dreamvm-nif`
/// already gives `Encode`/`Decode`, so an atom-typed NIF argument or return
/// value flows through `#[bif]` unchanged.
///
/// Fidelity note: Rustler's `Atom` is `Copy` (a `NIF_TERM` handle); DREAM's
/// atom identity is an `Arc<str>`, so this newtype is `Clone`, not `Copy`.
/// Source that moves an atom into two positions needs a `.clone()`. The common
/// case -- calling an `atoms!` accessor at each use site -- is unaffected, since
/// each call returns a fresh value.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Atom(erly_symbols::Atom);

impl Atom {
    /// Intern an atom from a name, env-free.
    ///
    /// This is the DREAM-native constructor the `atoms!` macro uses. Rustler's
    /// env-taking `Atom::from_str(env, s)` / `from_bytes(env, b)` arrive with
    /// the `Env` work (they are unreachable until a NIF can receive an `Env`).
    /// Fails for non-UTF-8 bytes or an atom past OTP's 255-char cap.
    #[inline]
    pub fn from_name(name: &str) -> Result<Self, erly_symbols::AtomError> {
        erly_symbols::Atom::from_utf8(name.as_bytes()).map(Atom)
    }

    /// The atom's text.
    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl dreamvm_nif::Encode for Atom {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        self.0.encode(builder);
    }
}

impl dreamvm_nif::Decode for Atom {
    #[inline]
    fn decode(term: dreamvm_nif::TermRef<'_>) -> Result<Self, dreamvm_nif::ConvError> {
        erly_symbols::Atom::decode(term).map(Atom)
    }
}

impl PartialEq<Term> for Atom {
    fn eq(&self, other: &Term) -> bool {
        matches!(other.view(), dreamvm_term::ReprView::Atom(a) if a.atom() == &self.0)
    }
}

/// Rustler's `atoms!` -- generate cached atom accessors.
///
/// `atoms! { ok, error, custom = "custom.name" }` expands to `pub fn ok()`,
/// `pub fn error()`, `pub fn custom()`, each returning the interned [`Atom`].
/// Same shape as Rustler's macro (a shared `RustlerAtoms` cell + per-atom
/// accessor), but interning is env-free, so no `OwnedEnv` is needed.
#[macro_export]
macro_rules! atoms {
    {
        $(
            $( #[$attr:meta] )*
            $name:ident $( = $str:expr )?
        ),* $(,)?
    } => {
        #[allow(non_snake_case)]
        struct RustlerAtoms {
            $( $name: $crate::Atom ),*
        }
        impl RustlerAtoms {
            fn get() -> &'static Self {
                use ::std::sync::OnceLock;
                static RUSTLER_ATOMS: OnceLock<RustlerAtoms> = OnceLock::new();
                RUSTLER_ATOMS.get_or_init(|| RustlerAtoms {
                    $( $name: $crate::atoms!(@make $name $( = $str )?) ),*
                })
            }
        }
        $(
            $( #[$attr] )*
            pub fn $name() -> $crate::Atom {
                RustlerAtoms::get().$name.clone()
            }
        )*
    };
    (@make $name:ident) => { $crate::atoms!(@make $name = ::core::stringify!($name)) };
    (@make $name:ident = $str:expr) => {
        $crate::Atom::from_name($str).expect("rustler::atoms!: bad atom string")
    };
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
/// The two **return** variants are returns in stock Rustler, not raises:
/// `Error::Atom(name)` makes the NIF *return* the bare atom, and `Error::Term(t)`
/// makes it *return* `{error, t}`.
///
/// `Error::Atom` is faithful through the `#[nif]` lowering: it folds the
/// `NifResult` before `#[bif]` sees it, so `Err(Error::Atom(s))` returns the
/// bare atom (see `dreamvm-rustler-macros`). This `From` impl is the *raise*
/// context -- `#[bif]`'s `.into()` for a `rustler::Error` that was NOT produced
/// through the `#[nif]` fold (e.g. a native `#[bif]` returning
/// `Result<T, rustler::Error>` directly, which has no return arm). There the
/// shim raises a **loud, self-labelled** `error:{rustler_shim_return_error,
/// Value}` rather than silently converting a return into a raise.
///
/// `Error::Term` is always loud here: faithfully returning `{error, t}` needs
/// the arbitrary payload `t` encoded, which is gated on the env-threaded
/// `Encoder` bridge (see the roadmap). Until then, a NIF that needs that return
/// convention should return `Ok({error, reason})` explicitly, which is
/// byte-identical on both runtimes.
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
    // A dirty `#[bif]`'s generated body references
    // `::dreamvm_resources::cancel::CancelToken`; the facade rewrite routes it
    // here, and the `#[nif]` dirty wrapper names the synthesized token param
    // through this alias.
    pub use dreamvm_resources as resources;
    pub use dreamvm_term as term;
    pub use erly_symbols as symbols;
    pub use inventory;
    pub use tokio;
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

    #[test]
    fn atom_round_trips_through_the_codec() {
        let a = Atom::from_name("ready").unwrap();
        let term = atom("ready");
        assert_eq!(dreamvm_nif::encode_to_term(&a), term);
        let decoded =
            <Atom as dreamvm_nif::Decode>::decode(dreamvm_nif::TermRef::new(&term)).unwrap();
        assert_eq!(decoded, a);
    }

    #[test]
    fn atom_partial_eq_term() {
        let a = Atom::from_name("ready").unwrap();
        assert!(a == atom("ready"));
        assert!(a != atom("waiting"));
        assert!(a != Term::int(1));
    }

    #[test]
    fn atom_rejects_invalid_names() {
        assert!(Atom::from_name(&"x".repeat(256)).is_err());
    }

    mod atoms_macro {
        crate::atoms! { ready, custom = "custom.name" }

        #[test]
        fn generates_named_env_free_accessors() {
            assert_eq!(ready().as_str(), "ready");
            assert_eq!(custom().as_str(), "custom.name");
            // Cached: repeated calls return equal atoms.
            assert_eq!(ready(), ready());
        }
    }

    #[test]
    fn make_subbinary_slices_or_badargs() {
        let binary = Binary(b"hello");
        assert_eq!(binary.make_subbinary(1, 3).ok().unwrap().as_slice(), b"ell");
        assert_eq!(
            binary.make_subbinary(0, 5).ok().unwrap().as_slice(),
            b"hello"
        );
        assert!(matches!(binary.make_subbinary(3, 5), Err(Error::BadArg)));
        assert!(matches!(
            binary.make_subbinary(usize::MAX, 1),
            Err(Error::BadArg)
        ));
    }

    #[test]
    fn owned_binary_allocates_mutates_and_reallocs() {
        let mut bin = OwnedBinary::new(3).unwrap();
        bin.as_mut_slice().copy_from_slice(&[1, 2, 3]);
        assert_eq!(bin.as_slice(), &[1, 2, 3]);
        assert!(bin.realloc(5));
        assert_eq!(bin.as_slice(), &[1, 2, 3, 0, 0]);
        // Encodes as a BEAM binary, not a list.
        assert_eq!(
            dreamvm_nif::encode_to_term(&bin),
            dreamvm_nif::encode_to_term(&dreamvm_nif::Bytes::from(vec![1, 2, 3, 0, 0])),
        );
    }

    #[test]
    fn bigint_round_trips_through_the_codec() {
        let value = BigInt::from(12_345_678_901_234_567_890_u128) * BigInt::from(1_000_000_u64);
        let term = dreamvm_nif::encode_to_term(&value);
        let decoded =
            <BigInt as dreamvm_nif::Decode>::decode(dreamvm_nif::TermRef::new(&term)).unwrap();
        assert_eq!(decoded, value);
    }
}
