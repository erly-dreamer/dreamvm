//! Fundamental vocabulary and error types for NIF codecs.

use dreamvm_error::Class as ExceptionClass;
use dreamvm_term::OwnedTerm;

/// A BEAM exception owned independently of the process that raised it.
///
/// Display prints the exception class and a human-readable semantic reason.
/// Formatting is bounded and reports truncation or unavailable projection
/// explicitly. Lists may use cons notation; opaque identities use the canonical
/// identity types' diagnostic notation. The exact reason and stacktrace remain
/// available independently of this display.
#[derive(Debug, Clone)]
pub struct BeamException {
    /// Whether the runner raised an `error`, `exit`, or `throw`.
    pub class: ExceptionClass,
    /// Exact canonical exception reason.
    pub reason: OwnedTerm,
    /// Exact canonical stacktrace supplied by the runner.
    pub stacktrace: OwnedTerm,
}

impl std::fmt::Display for BeamException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:", self.class.as_str())?;
        crate::exception_format::reason(&self.reason, formatter)
    }
}

impl std::error::Error for BeamException {}

/// Write a bounded human-readable diagnostic over an immutable owned reason.
///
/// This uses the same limits and unavailable markers as [`BeamException`]'s
/// display. It preserves the source and does not export resource identities.
///
/// # Errors
/// Returns the destination formatter's error if writing the diagnostic fails.
#[doc(hidden)]
pub fn format_owned_reason(
    reason: &OwnedTerm,
    formatter: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    crate::exception_format::reason(reason, formatter)
}

/// Runtime helpers used by selected derive expansions.
#[doc(hidden)]
pub mod __private {
    /// Resource derives use the defining crate through this stable path.
    pub use dreamvm_resources as resources;
    pub use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection};
    pub use erly_symbols::Atom;

    pub use crate::core_codec::{
        BeamDecode, BeamEncode, CachedAtomKey, CoreDecodeError, CoreEncodeError, FlatMapFieldCache,
        TermSink, TurnDecoder,
    };
    pub use dreamvm_core_word::{BrandWord, RawWord};

    /// Construct one compile-time-bounded protocol atom.
    #[must_use]
    pub fn known_atom(name: &'static str) -> Atom {
        Atom::known(name)
    }
}

/// Typed selected codec failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvError {
    expected: &'static str,
    observed: &'static str,
}

impl ConvError {
    /// Build one selected shape mismatch without exposing a resident view.
    #[doc(hidden)]
    pub fn wrong_type(expected: &'static str, observed: &'static str) -> Self {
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

/// Owned byte buffer encoded as a BEAM binary.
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
