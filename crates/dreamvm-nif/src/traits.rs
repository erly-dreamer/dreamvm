//! Core codec traits, kept in their own module so facade crates can re-export
//! the traits independently of the derive macros that share their names.

use dreamvm_term::Term;

use crate::{ConvError, TermBuilder, TermRef};

/// Decode an owned Rust value out of a [`TermRef`].
///
/// Owned outputs carry no borrow, so a handler generic over `Decode` works on
/// every native process tier. Decoding never grows the atom table.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be decoded from a term",
    label = "not a `Decode` type",
    note = "derive it with `#[derive(Decode)]`, or decode a type that already \
            implements `Decode` (scalars, `String`, `Vec<u8>`, atoms, resources)"
)]
pub trait Decode: Sized {
    /// Decode `term`, or report why it did not match this type.
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError>;
}

/// Decode a borrowed value out of a [`TermRef`] without copying.
///
/// `'a` is the backing lifetime. A call-slot borrow cannot cross a suspend;
/// message-backed borrows remain valid while their detached backing is alive.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be decoded as a borrow from a term",
    label = "not a `DecodeRef` type",
    note = "`DecodeRef` is the zero-copy set (`&str`, `&[u8]`, and types whose \
            fields all borrow); this type only produces owned values -- decode \
            it with `Decode` instead"
)]
pub trait DecodeRef<'a>: Sized {
    /// Decode `term` as a borrow of its backing.
    fn decode_ref(term: TermRef<'a>) -> Result<Self, ConvError>;
}

/// Encode a Rust value into a [`TermBuilder`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be encoded into a term",
    label = "not an `Encode` type",
    note = "derive it with `#[derive(Encode)]`. Encoding must own term storage: \
            pass `str` or `String` for text and `Bytes` for a BEAM binary. \
            `[u8]` and `Vec<u8>` are BEAM lists of integers, not binaries"
)]
pub trait Encode {
    /// Encode `self` into the sink.
    ///
    /// Implementations must call the sink exactly once. Producing no term or
    /// more than one term is a programmer error and panics when the result is
    /// finished.
    fn encode(&self, builder: &mut TermBuilder);

    /// Encode by value. Buffer-owning types move their storage, and composite
    /// implementations forward ownership to their fields instead of cloning
    /// through [`encode`](Self::encode).
    #[inline]
    fn encode_owned(self, builder: &mut TermBuilder)
    where
        Self: Sized,
    {
        self.encode(builder)
    }
}

impl<T: Encode + ?Sized> Encode for &T {
    #[inline]
    fn encode(&self, builder: &mut TermBuilder) {
        T::encode(*self, builder)
    }
}

/// Render typed service state as a map-shaped BEAM term for `sys:get_state/1`.
///
/// `#[derive(Inspect)]` uses field names as keys. `#[inspect(redact)]` replaces
/// a value with `'$redacted'`; state without an inspector renders as
/// `'$opaque'` at the runtime boundary.
pub trait Inspect {
    /// Render this value as a map-shaped term.
    fn inspect(&self) -> Term;
}
