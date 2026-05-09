//! Source-text span types: [`ByteRange`], [`FileId`], [`Span`].

/// Half-open byte range `[start, end)` within a single source.
///
/// Byte offsets are measured in UTF-8 bytes from the start of the file's
/// bytes. Defined here rather than reused from `rizer-source` so the
/// analysis tier does not pull `rizer-source`'s tree-sitter dep tree
/// through every analyzer. The shape matches `rizer_source::span::ByteRange`
/// field-for-field; conversion is a trivial copy when needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    /// Inclusive start byte offset.
    pub start: u32,
    /// Exclusive end byte offset.
    pub end: u32,
}

impl ByteRange {
    /// Construct a byte range. The constructor does not assert
    /// `start <= end`: a malformed range is a bug at the construction site,
    /// not user input, and downstream consumers (renderers) handle the
    /// degenerate case by displaying the start offset only.
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// Number of bytes in the range. Returns 0 if `end < start`.
    pub const fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// `true` if the range covers no bytes.
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// Opaque file identity. Numeric, consumer-managed.
///
/// Tools maintaining several files (e.g. comparing two BEAM pairs, walking
/// a project tree, indexing an OTP release) keep their own
/// `FileId -> path/contents` map. The renderer takes a [`crate::FileResolver`]
/// trait object to look the path and source up at render time. This crate
/// has no opinion about how `FileId` values are minted; consumers pick a
/// scheme (sequential counter, content-hash truncation, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId(pub u32);

/// A source-text byte range tagged with an opaque file identity.
///
/// `range` is the byte interval; `file` identifies which source the bytes
/// live in. Construction is allocation-free and `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    /// The file the range is within.
    pub file: FileId,
    /// The byte range within that file.
    pub range: ByteRange,
}

impl Span {
    /// Construct a span from a file id and a byte range.
    pub const fn new(file: FileId, range: ByteRange) -> Self {
        Self { file, range }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_range_len_and_empty() {
        assert_eq!(ByteRange::new(0, 0).len(), 0);
        assert!(ByteRange::new(0, 0).is_empty());
        assert_eq!(ByteRange::new(2, 7).len(), 5);
        assert!(!ByteRange::new(2, 7).is_empty());
        // Degenerate (end < start) reports len 0; constructor does not
        // reject because malformed ranges are construction-site bugs.
        assert_eq!(ByteRange::new(7, 2).len(), 0);
        assert!(ByteRange::new(7, 2).is_empty());
    }

    #[test]
    fn span_round_trip() {
        let span = Span::new(FileId(7), ByteRange::new(10, 25));
        assert_eq!(span.file, FileId(7));
        assert_eq!(span.range.start, 10);
        assert_eq!(span.range.end, 25);
        assert_eq!(span, span);
    }
}
