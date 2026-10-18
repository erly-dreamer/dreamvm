use crate::{Decoder, Env, Error, NifResult, SelectedCallTerm, Term};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// A newly allocated mutable binary tied to one normal or dirty NIF call.
///
/// Fill the buffer, then consume it into [`Binary`] or [`Term`] before
/// returning it to BEAM:
///
/// ```no_run
/// # fn make<'a>(env: rustler::Env<'a>) -> rustler::Binary<'a> {
/// let mut output = rustler::NewBinary::new(env, 4);
/// output.copy_from_slice(b"beam");
/// output.into()
/// # }
/// ```
///
/// Like Rustler 0.37, `NewBinary` is neither an [`crate::Encoder`] nor a [`Decoder`]
/// and cannot be resized or retained after its call. Consuming conversion is
/// the ownership boundary: DREAM keeps the bytes mutable only in this builder,
/// then freezes and roots an immutable term after mutable access has ended.
///
/// Upstream Rustler leaves newly allocated binary bytes unspecified. DREAM
/// zero-initializes them because safe Rust cannot expose uninitialized bytes,
/// but portable source must still write every byte it later observes. DREAM's
/// current representation copies completed nonempty bytes into immutable term
/// backing at freeze time. That is an implementation detail: this API promises
/// the resulting bytes and call lifetime, not zero-copy or ERTS small-binary
/// placement.
pub struct NewBinary<'a> {
    bytes: Vec<u8>,
    env: Env<'a>,
}

impl<'a> NewBinary<'a> {
    /// Allocate a mutable binary builder in `env`.
    ///
    /// # Panics
    ///
    /// Panics when the allocation request exceeds Rust's buffer limits or when
    /// `env` has no term arena. Out-of-memory behavior follows the global Rust
    /// allocator. Normal and dirty NIF bodies both have a call arena.
    #[inline]
    pub fn new(env: Env<'a>, size: usize) -> Self {
        assert!(
            env.scope.is_some(),
            "rustler::NewBinary requires a NIF call environment"
        );
        Self {
            bytes: vec![0_u8; size],
            env,
        }
    }

    /// Borrow the complete buffer.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// Mutably borrow the complete buffer.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl<'a> From<NewBinary<'a>> for Term<'a> {
    #[inline]
    fn from(new_binary: NewBinary<'a>) -> Self {
        Term::from_selected(
            new_binary.env,
            Arc::new(SelectedCallTerm::Binary(Arc::from(new_binary.bytes))),
        )
    }
}

impl<'a> From<NewBinary<'a>> for Binary<'a> {
    #[inline]
    fn from(new_binary: NewBinary<'a>) -> Self {
        let term = Term::from(new_binary);
        Binary::from_term(term).expect("a newly frozen binary term is a binary")
    }
}

impl Deref for NewBinary<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for NewBinary<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

/// A borrowed BEAM binary (Rustler's `Binary<'a>`).
///
/// A directly decoded binary aliases its call-scoped term backing. An iolist
/// is flattened into a separately rooted binary term, matching Rustler 0.37.4:
/// [`to_term`](Self::to_term), [`From<Binary> for Term`](Term), and normal
/// encoding all produce that flattened binary. This type dereferences to
/// `[u8]`, so `binary.iter()`, `binary.len()`, indexing, and slice methods work
/// unchanged.
#[derive(Clone, Copy)]
pub struct Binary<'a> {
    bytes: &'a [u8],
    term: Term<'a>,
}

impl<'a> Binary<'a> {
    /// Transfer an [`OwnedBinary`] into the current call arena.
    ///
    /// # Panics
    ///
    /// Never panics. The bytes are rooted immediately in the active call
    /// backend, so [`Self::from_term`] always finds a whole-binary shape.
    #[inline]
    pub fn from_owned(owned: OwnedBinary, env: Env<'a>) -> Self {
        let term = Term::from_selected(
            env,
            Arc::new(SelectedCallTerm::Binary(Arc::from(owned.into_vec()))),
        );
        Self::from_term(term).expect("a freshly rooted binary is a binary")
    }

    /// Copy this borrowed binary into independently owned mutable storage.
    #[inline]
    pub fn to_owned(&self) -> Option<OwnedBinary> {
        OwnedBinary::from_unowned(self)
    }

    /// Inspect a term as one binary, rejecting lists and other term shapes.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `term` is not a binary.
    #[inline]
    pub fn from_term(term: Term<'a>) -> Result<Self, Error> {
        let bytes = term.selected().binary_bytes().ok_or(Error::BadArg)?;
        Ok(Binary { bytes, term })
    }

    /// Flatten byte iodata in the current call arena.
    ///
    /// Nested proper lists and binary tails are accepted. Integer tails and
    /// integers outside the byte range return `BadArg`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` for invalid byte iodata, or raises
    /// `system_limit` if flattening scratch cannot be reserved.
    ///
    pub fn from_iolist(term: Term<'a>) -> NifResult<Self> {
        let env = term.get_env();
        let mut pending = Vec::new();
        pending
            .try_reserve(1)
            .map_err(|_| Error::RaiseAtom("system_limit"))?;
        pending.push((term.selected().clone(), false));
        let mut bytes = Vec::new();
        while let Some((value, head)) = pending.pop() {
            if let Some(binary) = value.binary_bytes() {
                bytes
                    .try_reserve(binary.len())
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                bytes.extend_from_slice(binary);
            } else if value.kind_name() == "nil" {
                continue;
            } else if let Some((first, tail)) = value.cons_head_tail() {
                pending
                    .try_reserve(2)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                pending.push((tail, false));
                pending.push((first, true));
            } else if head {
                let byte = u32::decode(Term::from_selected(env, value))?;
                let byte = u8::try_from(byte).map_err(|_| Error::BadArg)?;
                bytes
                    .try_reserve(1)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                bytes.push(byte);
            } else {
                return Err(Error::BadArg);
            }
        }
        Self::from_term(Term::from_selected(
            env,
            Arc::new(SelectedCallTerm::Binary(Arc::from(bytes))),
        ))
    }

    /// Return this binary as a term in the supplied call environment.
    #[inline]
    pub fn to_term<'other>(&self, env: Env<'other>) -> Term<'other> {
        self.term.in_call_env(env)
    }

    /// The inspected bytes, either borrowed directly or from a rooted iolist
    /// flattening in the same call arena.
    #[inline]
    pub fn as_slice(&self) -> &'a [u8] {
        self.bytes
    }

    /// Select `length` bytes beginning at `offset`.
    ///
    /// Results through 64 bytes copy when installed in BEAM; larger results
    /// retain the original binary backing, including nested and unaligned
    /// source windows.
    ///
    /// # Errors
    ///
    /// Returns `BadArg` if the byte range overflows or exceeds this binary,
    /// or raises `system_limit` if backing ownership cannot be admitted.
    #[inline]
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Binary<'a>> {
        offset
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(Error::BadArg)?;
        let source = match self.term.selected().as_ref() {
            SelectedCallTerm::RetainedBinary(range) => range.clone(),
            SelectedCallTerm::Binary(bytes) => {
                dreamvm_term::RetainedBinaryRange::try_from_shared_bytes(Arc::clone(bytes))
                    .map_err(|_| Error::RaiseAtom("system_limit"))?
            }
            SelectedCallTerm::NativeResourceBinary(lease) => {
                dreamvm_term::RetainedBinaryRange::try_from_native_resource(lease.clone())
                    .map_err(|_| Error::RaiseAtom("system_limit"))?
            }
            SelectedCallTerm::Bounded { document, node } => match document.kind(*node) {
                Some(dreamvm_bif_traits::NifLoadTermNodeKind::RetainedBinary(range)) => {
                    range.clone()
                }
                _ => {
                    dreamvm_term::RetainedBinaryRange::try_from_shared_bytes(Arc::from(self.bytes))
                        .map_err(|_| Error::RaiseAtom("system_limit"))?
                }
            },
            _ => return Err(Error::BadArg),
        };
        let range = source
            .checked_byte_subrange(offset, length)
            .ok_or(Error::BadArg)?;
        Self::from_term(Term::from_selected(
            self.term.get_env(),
            Arc::new(SelectedCallTerm::RetainedBinary(range)),
        ))
    }
}

impl<'a> From<Binary<'a>> for Term<'a> {
    #[inline]
    fn from(binary: Binary<'a>) -> Self {
        binary.term
    }
}

impl std::borrow::Borrow<[u8]> for Binary<'_> {
    #[inline]
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Deref for Binary<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.bytes
    }
}

impl Hash for Binary<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl PartialEq for Binary<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for Binary<'_> {}

/// An owned, mutable BEAM binary buffer (Rustler's `OwnedBinary`).
///
/// Encodes as a BEAM binary. A `Vec<u8>` in DREAM's codec is a *list* of
/// integers, not a binary, so owned binary data must go through this type. It
/// is backed by an owned, growable buffer so the Rustler mutation surface
/// (`new` + zeroed alloc, `as_mut_slice`, `realloc`) works; the bytes become a
/// DREAM [`Bytes`](dreamvm_nif::Bytes) at encode time.
///
/// Construct a portable Rustler value with the upstream `new` plus mutable
/// slice surface:
///
/// ```
/// let bytes = b"beam";
/// let mut binary = rustler::OwnedBinary::new(bytes.len()).unwrap();
/// binary.as_mut_slice().copy_from_slice(bytes);
/// ```
pub struct OwnedBinary(pub(crate) Vec<u8>);

impl OwnedBinary {
    /// Allocate a zero-filled owned binary of `size` bytes (Rustler's
    /// `OwnedBinary::new`). Returns `None` only on the (practically
    /// unreachable) allocation-request overflow, matching Rustler's fallible
    /// signature.
    #[inline]
    pub fn new(size: usize) -> Option<Self> {
        Some(OwnedBinary(vec![0_u8; size]))
    }

    /// Copy a borrowed binary into independently owned mutable storage.
    #[inline]
    pub fn from_unowned(src: &Binary<'_>) -> Option<Self> {
        Some(OwnedBinary(src.as_slice().to_vec()))
    }

    /// View the bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Mutable view of the bytes (Rustler's `OwnedBinary::as_mut_slice`).
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// Resize the buffer (new bytes zero-filled), Rustler's
    /// `OwnedBinary::realloc`. Always succeeds on DREAM's owned buffer.
    #[inline]
    pub fn realloc(&mut self, size: usize) -> bool {
        self.0.resize(size, 0);
        true
    }

    /// Resize, always succeeding (an owned buffer never needs the copy
    /// fallback); Rustler's `OwnedBinary::realloc_or_copy`.
    #[inline]
    pub fn realloc_or_copy(&mut self, size: usize) {
        self.0.resize(size, 0);
    }

    /// Transfer this owned buffer into the supplied call environment.
    #[inline]
    pub fn release(self, env: Env<'_>) -> Binary<'_> {
        Binary::from_owned(self, env)
    }

    #[inline]
    pub(crate) fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl Deref for OwnedBinary {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::DerefMut for OwnedBinary {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl std::borrow::Borrow<[u8]> for OwnedBinary {
    #[inline]
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::borrow::BorrowMut<[u8]> for OwnedBinary {
    #[inline]
    fn borrow_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Hash for OwnedBinary {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl PartialEq for OwnedBinary {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for OwnedBinary {}

impl PartialEq<Binary<'_>> for OwnedBinary {
    #[inline]
    fn eq(&self, other: &Binary<'_>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<OwnedBinary> for Binary<'_> {
    #[inline]
    fn eq(&self, other: &OwnedBinary) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl FromIterator<u8> for OwnedBinary {
    #[inline]
    fn from_iter<T: IntoIterator<Item = u8>>(iter: T) -> Self {
        OwnedBinary(iter.into_iter().collect())
    }
}
