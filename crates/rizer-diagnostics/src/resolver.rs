//! [`FileResolver`] trait + [`NoSourceResolver`] no-op implementation.

use crate::FileId;

/// Resolver invoked by renderers to translate [`FileId`] into a path string
/// and (optionally) a 1-based line/column projection of a byte offset.
///
/// Consumers maintaining sources implement this against their own line-map
/// table (typically `rizer_source::span::LineMap`). Returning `None` is
/// always acceptable -- the renderer falls back to byte-offset reporting.
pub trait FileResolver {
    /// The display path for `id`. May return a logical path
    /// (`"foo/bar.erl"`), a fully-qualified path, or any other
    /// human-meaningful string. Returns `None` when the resolver has no
    /// path for that id.
    fn path(&self, id: FileId) -> Option<&str>;

    /// Project a byte offset into a 1-based `(line, column)` pair.
    /// Returns `None` when the resolver has no source bytes for that
    /// file -- the renderer falls back to byte offsets.
    fn line_column(&self, id: FileId, byte_offset: u32) -> Option<(u32, u32)>;
}

/// No-op resolver. Used when the consumer has no source bytes for any
/// diagnostic in the set; the renderer prints byte offsets directly.
///
/// `NoSourceResolver` is a unit struct so it has no allocation cost and
/// can be passed by reference via `&NoSourceResolver`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSourceResolver;

impl FileResolver for NoSourceResolver {
    fn path(&self, _id: FileId) -> Option<&str> {
        None
    }

    fn line_column(&self, _id: FileId, _byte_offset: u32) -> Option<(u32, u32)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_source_resolver_returns_none() {
        let r = NoSourceResolver;
        assert!(r.path(FileId(0)).is_none());
        assert!(r.path(FileId(42)).is_none());
        assert!(r.line_column(FileId(0), 0).is_none());
        assert!(r.line_column(FileId(7), 100).is_none());
    }
}
