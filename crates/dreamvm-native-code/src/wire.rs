//! Little-endian wire codecs for native artifacts, manifests, and diagnostics.

use core::fmt;

/// Wire decoding error for fixed-size reads and bounded lengths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundedLenError {
    /// Input ended before the requested bytes could be read.
    Truncated,
    /// A length or count exceeded its configured bound.
    Limit {
        /// Bounded field or collection description.
        what: &'static str,
        /// Decoded count or length.
        actual: u64,
        /// Maximum allowed count or length.
        limit: usize,
    },
    /// A wire length did not fit the host address space.
    HostSize(&'static str),
}

impl fmt::Display for BoundedLenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated input"),
            Self::Limit {
                what,
                actual,
                limit,
            } => {
                write!(f, "{what} {actual} exceeds limit {limit}")
            }
            Self::HostSize(what) => write!(f, "{what} does not fit host address space"),
        }
    }
}

impl std::error::Error for BoundedLenError {}

/// Sequential little-endian byte writer for canonical serialization.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeWriter(pub(crate) Vec<u8>);

impl LeWriter {
    /// Construct an empty writer.
    pub(crate) fn new() -> Self {
        Self(Vec::new())
    }

    /// Extract the finished byte buffer.
    pub(crate) fn into_inner(self) -> Vec<u8> {
        self.0
    }

    /// Append exact bytes.
    pub(crate) fn fixed(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// Append one byte.
    pub(crate) fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    /// Append a little-endian `u16`.
    pub(crate) fn u16(&mut self, value: u16) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Append a little-endian `u32`.
    pub(crate) fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Append a little-endian `u64`.
    pub(crate) fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Append a little-endian `i64`.
    pub(crate) fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Append a boolean byte (`0` or `1`).
    pub(crate) fn boolean(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    /// Append length-prefixed bytes (`u64` length followed by payload).
    pub(crate) fn bytes(&mut self, value: &[u8]) {
        self.u64(value.len() as u64);
        self.fixed(value);
    }

    /// Append a length-prefixed UTF-8 string (`u64` length followed by bytes).
    pub(crate) fn string(&mut self, value: &str) {
        self.bytes(value.as_bytes());
    }

    /// Append 3 zeroed reserved bytes.
    pub(crate) fn reserved_u24(&mut self) {
        self.fixed(&[0; 3]);
    }

    /// Append 7 zeroed reserved bytes.
    pub(crate) fn reserved_u56(&mut self) {
        self.fixed(&[0; 7]);
    }
}

/// Sequential little-endian byte reader for canonical deserialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LeReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> LeReader<'a> {
    /// Wrap a byte slice starting at position 0.
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    /// Return remaining unread bytes.
    pub(crate) const fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    /// Whether all bytes have been consumed.
    pub(crate) const fn is_empty(&self) -> bool {
        self.position == self.bytes.len()
    }

    /// Consume and return `len` exact bytes.
    pub(crate) fn take(&mut self, len: usize) -> Result<&'a [u8], BoundedLenError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(BoundedLenError::Truncated)?;
        if end > self.bytes.len() {
            return Err(BoundedLenError::Truncated);
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    /// Consume a fixed-size byte array.
    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], BoundedLenError> {
        let slice = self.take(N)?;
        Ok(slice.try_into().expect("slice has length N"))
    }

    /// Read one `u8`.
    pub(crate) fn u8(&mut self) -> Result<u8, BoundedLenError> {
        Ok(self.take(1)?[0])
    }

    /// Read a little-endian `u16`.
    pub(crate) fn u16(&mut self) -> Result<u16, BoundedLenError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    /// Read a little-endian `u32`.
    pub(crate) fn u32(&mut self) -> Result<u32, BoundedLenError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Read a little-endian `u64`.
    pub(crate) fn u64(&mut self) -> Result<u64, BoundedLenError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// Read a little-endian `i64`.
    pub(crate) fn i64(&mut self) -> Result<i64, BoundedLenError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    /// Read a `u64` length and verify it does not exceed `limit`.
    pub(crate) fn bounded_len(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<usize, BoundedLenError> {
        let value = self.u64()?;
        if value > limit as u64 {
            return Err(BoundedLenError::Limit {
                what,
                actual: value,
                limit,
            });
        }
        usize::try_from(value).map_err(|_| BoundedLenError::HostSize(what))
    }

    /// Verify that the next `count` bytes are zero.
    pub(crate) fn reserved_bytes(&mut self, count: usize) -> Result<bool, BoundedLenError> {
        let bytes = self.take(count)?;
        Ok(bytes.iter().all(|&b| b == 0))
    }

    /// Verify that the next `u8` is zero.
    pub(crate) fn reserved_u8(&mut self) -> Result<bool, BoundedLenError> {
        Ok(self.u8()? == 0)
    }

    /// Verify that the next `u16` is zero.
    pub(crate) fn reserved_u16(&mut self) -> Result<bool, BoundedLenError> {
        Ok(self.u16()? == 0)
    }

    /// Verify that the next 3 bytes are zero.
    pub(crate) fn reserved_u24(&mut self) -> Result<bool, BoundedLenError> {
        self.reserved_bytes(3)
    }

    /// Verify that the next `u32` is zero.
    pub(crate) fn reserved_u32(&mut self) -> Result<bool, BoundedLenError> {
        Ok(self.u32()? == 0)
    }

    /// Verify that the next 7 bytes are zero.
    pub(crate) fn reserved_u56(&mut self) -> Result<bool, BoundedLenError> {
        self.reserved_bytes(7)
    }
}
