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

/// A NIF result -- Rustler's `NifResult<T>`.
///
/// A raised error is DREAM's [`Exception`](dreamvm_error::Exception). Rustler's
/// `Error` enum (`BadArg`/`Atom`/`RaiseTerm`/...) is not yet mapped: `#[bif]`
/// forwards a `Result` error arm straight to a raise, so the error type must be
/// `Exception`. A fallible NIF that constructs a `rustler::Error` value is not
/// covered by this shim yet -- see the crate scope doc.
pub type NifResult<T> = Result<T, dreamvm_error::Exception>;

// Follow-up surface (not in this commit, none needed by the common performance
// profile the ported NIFs use): `Env<'a>` / call-scoped verbs over DREAM's
// `EnvOps`; a Rustler-shaped `Error` enum + `Encoder`/`Decoder` traits (these
// do not forward 1:1 to DREAM's builder-based `Encode`/`Decode` and to a
// `Result`-to-raise that expects `Exception`, so they need a design pass rather
// than a forced mapping); `Atom`. See the crate scope doc.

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
