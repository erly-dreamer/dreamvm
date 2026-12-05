//! Byte-offset span types and line/column conversion utilities.
//!
//! [`ByteRange`] is a half-open `[start, end)` byte interval within a single
//! source file. [`LineMap`] builds a sorted table of line-start offsets at
//! construction time and answers offset <-> (line, column) queries in O(log n).
//!
//! Both line and column numbers are **1-based**. Column is measured in UTF-8
//! bytes, not Unicode codepoints or UTF-16 code units. LSP callers that need
//! UTF-16 column widths must apply their own transformation.

/// A half-open byte range `[start, end)` within a source file.
///
/// Matches the byte-offset shape of [`tree_sitter::Node::start_byte`] /
/// [`tree_sitter::Node::end_byte`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    /// Inclusive start byte offset.
    pub start: u32,
    /// Exclusive end byte offset.
    pub end: u32,
}

/// Largest source length representable by the crate's `u32` byte
/// coordinates: `u32::MAX - 1`. At `u32::MAX` bytes, `u32::MAX` newlines
/// would wrap the one-based line counter to zero, and a single-line
/// source would push the exclusive end column to `u32::MAX`, colliding
/// with the `end - 1` byte position.
pub(crate) const MAX_SOURCE_BYTES: usize = (u32::MAX - 1) as usize;

/// Reject source lengths outside the crate's `u32` byte-coordinate domain.
///
/// [`ByteRange`], tree-sitter node positions, and rowan's `TextSize` are all
/// 32-bit; a longer source cannot be represented losslessly, and narrowing
/// its offsets would silently corrupt spans (and break `LineMap`'s sorted
/// line-start table). Callers must chunk or refuse such inputs.
pub(crate) fn check_source_len(len: usize) {
    assert!(
        len <= MAX_SOURCE_BYTES,
        "source exceeds the {}-byte offset domain of erly-source spans",
        MAX_SOURCE_BYTES
    );
}

impl ByteRange {
    /// Returns `true` if `offset` falls within `[start, end)`.
    #[inline]
    pub fn contains(self, offset: u32) -> bool {
        offset >= self.start && offset < self.end
    }

    /// Returns `true` if `self` and `other` share at least one byte.
    ///
    /// An empty range (`start == end`) shares no bytes with anything,
    /// including another empty range at the same offset.
    #[inline]
    pub fn overlaps(self, other: ByteRange) -> bool {
        self.start.max(other.start) < self.end.min(other.end)
    }
}

/// A 1-based line / 1-based column position.
///
/// Column is measured in UTF-8 bytes within the line (not codepoints, not
/// UTF-16). LSP callers must apply their own column-width conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineColumn {
    /// 1-based line number.
    pub line: u32,
    /// 1-based byte column within the line.
    pub column: u32,
}

/// Precomputed table of line-start byte offsets for O(log n) offset/line-column
/// conversion.
///
/// Build once from a source string with [`LineMap::new`]; the resulting map is
/// immutable. All queries are pure binary searches with no allocation.
///
/// # Line numbering
///
/// Lines are 1-based. The first line always starts at byte offset 0. A newline
/// byte (`\n`) ends its line; the line following it starts at the next byte.
/// A source with no trailing newline has the same number of lines as the count
/// of `\n` bytes plus one.
pub struct LineMap {
    /// `line_starts[i]` is the byte offset of the first byte on line `i+1`
    /// (i.e., line_starts is 0-indexed, lines are 1-based).
    line_starts: Vec<u32>,
    /// Total byte length of the source. Used to bound column checks on the
    /// last line, where there is no next line start to compare against.
    total_bytes: u32,
}

impl LineMap {
    /// Build a line map from UTF-8 source text.
    ///
    /// Cost: O(n) over the source bytes. The resulting map answers queries in
    /// O(log n).
    ///
    /// # Panics
    ///
    /// Panics when `source` exceeds the crate's `u32` byte-coordinate
    /// domain (`u32::MAX - 1` bytes): the crate's byte coordinates are
    /// `u32`, and narrowing a longer source's offsets would silently
    /// corrupt the line table.
    pub fn new(source: &str) -> Self {
        check_source_len(source.len());
        // Keep construction single-pass while avoiding growth from capacity
        // one for ordinary source files. Newline-dense generated input can
        // still grow geometrically beyond this conservative estimate.
        const ESTIMATED_BYTES_PER_LINE: usize = 64;
        let estimated_lines = source.len() / ESTIMATED_BYTES_PER_LINE + 1;
        let mut line_starts = Vec::with_capacity(estimated_lines);
        line_starts.push(0u32);
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push((i + 1) as u32);
            }
        }
        LineMap {
            line_starts,
            total_bytes: source.len() as u32,
        }
    }

    /// Translate a byte offset into a [`LineColumn`].
    ///
    /// Both line and column are 1-based. Column is a byte offset from the
    /// line's start. Clamped to the last known line if `offset` is past the
    /// end of the source.
    pub fn line_column(&self, offset: u32) -> LineColumn {
        let idx = self
            .line_starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1);
        let line = (idx + 1) as u32;
        let column = (offset - self.line_starts[idx]).saturating_add(1);
        LineColumn { line, column }
    }

    /// Translate a byte range into a pair of `(start, end)` [`LineColumn`]s.
    ///
    /// Both endpoints are translated independently. The end is the exclusive
    /// end of the range; callers wanting the last byte's position of a
    /// nonempty range should subtract one from `span.end` before calling.
    pub fn range(&self, span: ByteRange) -> (LineColumn, LineColumn) {
        (self.line_column(span.start), self.line_column(span.end))
    }

    /// Translate a [`LineColumn`] (1-based) back to a byte offset.
    ///
    /// Returns `None` if the line number is past the end of the source, or
    /// if the column is past the end of that line's byte content.
    ///
    /// # Empty-source contract
    ///
    /// `offset(LineColumn { line: 1, column: 1 })` on an empty source
    /// returns `Some(0)` -- the insertion point at the start of the file.
    /// This is the only position that is valid on an empty source; all other
    /// `(line, column)` pairs return `None`.
    pub fn offset(&self, lc: LineColumn) -> Option<u32> {
        if lc.line == 0 {
            return None;
        }
        let idx = (lc.line - 1) as usize;
        let line_start = *self.line_starts.get(idx)?;
        if lc.column == 0 {
            return None;
        }
        let col_offset = lc.column - 1;
        let byte_offset = line_start.checked_add(col_offset)?;
        // Check that we have not run past the next line's start (mid-file lines)
        // or past the total source length (last line).
        //
        // Special case: an empty source (total_bytes == 0) has no valid byte
        // positions, but offset 0 is the defined insertion-point contract
        // documented on `offset`. For all non-empty sources the strict bound
        // is `byte_offset < total_bytes`.
        if let Some(&next_start) = self.line_starts.get(idx + 1) {
            if byte_offset >= next_start {
                return None;
            }
        } else if self.total_bytes == 0 {
            // Empty source: only offset 0 (column 1) is accepted.
            if byte_offset != 0 {
                return None;
            }
        } else if byte_offset >= self.total_bytes {
            return None;
        }
        Some(byte_offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_source_len_accepts_the_domain_boundary() {
        check_source_len(0);
        check_source_len(u32::MAX as usize - 1);
    }

    #[test]
    #[should_panic(expected = "offset domain of erly-source spans")]
    fn check_source_len_refuses_the_u32_max_boundary() {
        check_source_len(u32::MAX as usize);
    }

    #[test]
    fn overlaps_shared_byte_matrix() {
        let range = |start, end| ByteRange { start, end };
        assert!(range(0, 10).overlaps(range(5, 15)));
        assert!(!range(0, 5).overlaps(range(5, 10)));
        // Empty ranges share no bytes, even nested at the same offset.
        assert!(!range(5, 5).overlaps(range(0, 10)));
        assert!(!range(5, 5).overlaps(range(5, 5)));
    }
}
