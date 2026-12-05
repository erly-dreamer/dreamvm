//! Independently owned byte segments from a validated ETF encoder.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;

// The source owns its immutable byte window; no protocol or term identity
// enters this erased storage boundary.
trait PreparedByteSource: Send + Sync {
    fn bytes(&self) -> &[u8];
}

impl<T: AsRef<[u8]> + Send + Sync> PreparedByteSource for [T; 1] {
    fn bytes(&self) -> &[u8] {
        self[0].as_ref()
    }
}

/// One independently owned version-free ETF byte segment.
///
/// Retained sources must expose the same immutable byte window for their entire
/// lifetime. The protocol validates lengths, not ETF syntax or source contents.
#[doc(hidden)]
pub struct EncodedEtfChunk {
    source: EncodedEtfChunkSource,
}

enum EncodedEtfChunkSource {
    Copied(Box<[u8]>),
    Retained(Box<dyn PreparedByteSource>),
}

impl fmt::Debug for EncodedEtfChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedEtfChunk").finish_non_exhaustive()
    }
}

impl EncodedEtfChunk {
    /// Admit an immutable byte owner without copying its byte window.
    ///
    /// Allocation or excess-capacity refusal returns the exact original source.
    /// No allocation occurs after that source moves into the admitted seat.
    pub fn try_from_owner<T>(source: T) -> Result<Self, T>
    where
        T: AsRef<[u8]> + Send + Sync + 'static,
    {
        let mut seat = Vec::new();
        if seat.try_reserve_exact(1).is_err()
            || (core::mem::size_of::<T>() != 0 && seat.capacity() != 1)
        {
            return Err(source);
        }
        // ZST vectors have capacity usize::MAX and need no allocation. Every
        // non-ZST seat has exact capacity, so into_boxed_slice cannot shrink it.
        seat.push(source);
        let seat: Box<[T; 1]> = seat
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted source seat"));
        Ok(Self {
            source: EncodedEtfChunkSource::Retained(seat),
        })
    }

    /// Length of the retained byte window.
    pub fn len(&self) -> usize {
        self.as_ref().len()
    }

    /// Whether the retained byte window is empty.
    pub fn is_empty(&self) -> bool {
        self.as_ref().is_empty()
    }

    /// Lend mutable bytes only from fully owned storage (the
    /// `From<Box<[u8]>>` path); retained sources stay immutable.
    pub fn owned_bytes_mut(&mut self) -> Option<&mut [u8]> {
        match &mut self.source {
            EncodedEtfChunkSource::Copied(bytes) => Some(bytes),
            EncodedEtfChunkSource::Retained(_) => None,
        }
    }
}

impl From<Box<[u8]>> for EncodedEtfChunk {
    fn from(bytes: Box<[u8]>) -> Self {
        Self {
            source: EncodedEtfChunkSource::Copied(bytes),
        }
    }
}

impl AsRef<[u8]> for EncodedEtfChunk {
    fn as_ref(&self) -> &[u8] {
        match &self.source {
            EncodedEtfChunkSource::Copied(bytes) => bytes,
            EncodedEtfChunkSource::Retained(source) => source.bytes(),
        }
    }
}
