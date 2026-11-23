//! Fundamental vocabulary, byte wrappers, request trait, and error types for NIF codecs.

/// BEAM exception class raised by an evaluated or imported function.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ExceptionClass {
    /// Runtime error (`erlang:error/1,2`).
    Error,
    /// Process exit (`erlang:exit/1`).
    Exit,
    /// Non-local return (`erlang:throw/1`).
    Throw,
}

impl ExceptionClass {
    /// Canonical lowercase OTP class atom name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Exit => "exit",
            Self::Throw => "throw",
        }
    }

    /// Parse `"error"`, `"exit"`, or `"throw"` (defaulting unknown strings to `Error`).
    #[must_use]
    pub fn from_class_str(s: &str) -> Self {
        match s {
            "exit" => Self::Exit,
            "throw" => Self::Throw,
            _ => Self::Error,
        }
    }
}

impl std::fmt::Display for ExceptionClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A BEAM exception owned independently of the process that raised it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamException {
    /// Whether the runner raised an `error`, `exit`, or `throw`.
    pub class: ExceptionClass,
    /// Human-readable or atom name of the raised reason.
    pub reason: String,
    /// Optional atom name when the raised reason is an atom.
    pub reason_atom: Option<String>,
}

impl std::fmt::Display for BeamException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.class.as_str(), self.reason)
    }
}

impl std::error::Error for BeamException {}

/// Typed shape mismatch failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvError {
    expected: &'static str,
    observed: &'static str,
}

impl ConvError {
    /// Construct a shape mismatch error.
    #[doc(hidden)]
    #[must_use]
    pub const fn wrong_type(expected: &'static str, observed: &'static str) -> Self {
        Self { expected, observed }
    }
}

impl std::fmt::Display for ConvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "expected {}, observed {}",
            self.expected, self.observed
        )
    }
}

impl std::error::Error for ConvError {}

/// Owned byte buffer encoded as a BEAM binary (`<<...>>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Bytes(pub(crate) Vec<u8>);

impl Bytes {
    /// Copy one byte slice.
    #[must_use]
    pub fn copy_from_slice(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }

    /// Borrow the bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Consume the bytes.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl From<&[u8]> for Bytes {
    fn from(value: &[u8]) -> Self {
        Self(value.to_vec())
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::borrow::Borrow<[u8]> for Bytes {
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

/// Intentional list of byte integers (`[0..=255]`) across a BEAM boundary,
/// distinct from [`Bytes`] (`<<...>>` binary).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ByteList(pub Vec<u8>);

impl ByteList {
    /// Borrow the byte slice.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Consume into the inner `Vec<u8>`.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for ByteList {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl std::ops::Deref for ByteList {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Associates a typed synchronous `$gen_call` request with its reply type.
pub trait Request: crate::core_codec::BeamEncode {
    /// Reply value returned to callers for this request.
    type Reply: crate::core_codec::BeamEncode + for<'a> crate::core_codec::BeamDecode<'a>;
}

impl<T: Request + ?Sized> Request for &T {
    type Reply = T::Reply;
}

/// Runtime helpers used by `dreamvm-nif-derive` expansions.
#[doc(hidden)]
pub mod __private {
    pub use dreamvm_core_word::{BrandWord, RawWord};
    pub use dreamvm_resources as resources;
    pub use erly_symbols::Atom;

    pub use crate::core_codec::{
        BeamDecode, BeamEncode, CachedAtomKey, CoreDecodeError, CoreEncodeError, FlatMapFieldCache,
        Inspect, TermSink, TurnDecoder, render_inspect_to_detached_slab,
    };
    pub use crate::types::Request;

    /// Construct one compile-time-bounded protocol atom.
    #[must_use]
    pub fn known_atom(name: &'static str) -> Atom {
        Atom::known(name)
    }
}
