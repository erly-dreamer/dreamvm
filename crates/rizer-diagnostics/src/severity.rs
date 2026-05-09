//! Per-diagnostic severity. Ordered increasing.

/// Per-diagnostic severity. Ordered increasing.
///
/// `Hint < Note < Warning < Error`. Rendering and aggregation rely on this
/// ordering; e.g. `diags.iter().map(|d| d.severity).max()` returns the
/// most-severe entry's severity.
///
/// The four levels intentionally match LSP's
/// `Hint / Information / Warning / Error` semantically, while keeping a
/// rizer-native enum representation that is not bound to LSP's wire
/// numbering. Projection to `lsp_types::DiagnosticSeverity` is a one-line
/// match in any future LSP bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Refactoring or cleanup suggestion. Lowest priority; non-promoting in
    /// any aggregation. Use for diagnostics that are about code quality
    /// rather than correctness.
    Hint,
    /// Informational; provides context. Used for skipped checks and "no
    /// problem detected, but here is what we observed" findings. Promotes
    /// only above `Hint`.
    Note,
    /// Likely problem; operator review recommended. The analyzer has
    /// evidence that something is wrong but cannot prove it.
    Warning,
    /// Definite problem the analyzer is confident about.
    Error,
}

impl Severity {
    /// The display string used by [`crate::render_compact`]:
    /// `"hint"`, `"note"`, `"warning"`, `"error"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Hint => "hint",
            Severity::Note => "note",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_is_increasing() {
        assert!(Severity::Hint < Severity::Note);
        assert!(Severity::Note < Severity::Warning);
        assert!(Severity::Warning < Severity::Error);
    }

    #[test]
    fn aggregation_picks_max() {
        let levels = [Severity::Note, Severity::Warning, Severity::Hint];
        assert_eq!(levels.iter().copied().max(), Some(Severity::Warning));
    }

    #[test]
    fn display_matches_as_str() {
        for s in [
            Severity::Hint,
            Severity::Note,
            Severity::Warning,
            Severity::Error,
        ] {
            assert_eq!(format!("{s}"), s.as_str());
        }
    }
}
