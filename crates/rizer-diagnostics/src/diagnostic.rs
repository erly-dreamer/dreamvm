//! [`Diagnostic`] and [`DiagnosticNote`].

use crate::{DiagnosticCode, Severity, Span};

/// One diagnostic emitted by an analyzer.
///
/// `code` is the stable, machine-routable identifier; `message` is the
/// operator-facing prose. `primary_span` locates the finding in source
/// when a location is available (`None` for analysis output that has no
/// source-text counterpart -- e.g. comparing BEAM bytes); `notes` carry
/// related secondary spans for context ("the conflicting definition is
/// here").
///
/// The shape is intentionally narrow. Crate-specific structured payloads
/// (e.g. `BTreeSet<Pid>`, `ChangeConfidence`) live in the producing
/// crate's typed kind enum; `Diagnostic` is the cross-analyzer wire
/// projection. Both shapes coexist by design -- consumers needing
/// machine-actionable structured data reach for the typed kind; consumers
/// that want a uniform output (renderers, LSP bridges, batch CI tools)
/// reach for `Diagnostic`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Severity. See [`Severity`] for the four levels and their semantics.
    pub severity: Severity,
    /// Stable machine-routable identifier.
    pub code: DiagnosticCode,
    /// Operator-facing prose. English at v0.1.
    pub message: String,
    /// Source location, if available.
    pub primary_span: Option<Span>,
    /// Related secondary spans / messages.
    pub notes: Vec<DiagnosticNote>,
}

impl Diagnostic {
    /// Construct a diagnostic with no span and no notes. The most common
    /// shape for analyses that have no source-text counterpart.
    pub fn new(severity: Severity, code: DiagnosticCode, message: impl Into<String>) -> Self {
        Self {
            severity,
            code,
            message: message.into(),
            primary_span: None,
            notes: Vec::new(),
        }
    }

    /// Builder: attach a primary span.
    pub fn with_primary_span(mut self, span: Span) -> Self {
        self.primary_span = Some(span);
        self
    }

    /// Builder: attach a related-information note.
    pub fn with_note(mut self, note: DiagnosticNote) -> Self {
        self.notes.push(note);
        self
    }
}

/// One related-information entry attached to a diagnostic.
///
/// Mirrors LSP's `DiagnosticRelatedInformation` semantically. Used for
/// "see also" pointers ("the conflicting export was declared here", "the
/// callback contract is defined here"). A note without a span is a plain
/// follow-up message ("the upgrade plan declares this module under both
/// `update` and `load`").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticNote {
    /// Note prose.
    pub message: String,
    /// Location of the related element, if available.
    pub span: Option<Span>,
}

impl DiagnosticNote {
    /// Construct a span-less note.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            span: None,
        }
    }

    /// Builder: attach a span.
    pub fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ByteRange, FileId};

    const CODE: DiagnosticCode = DiagnosticCode::new("hcr-safety", "export-removed");

    #[test]
    fn new_yields_empty_span_and_notes() {
        let d = Diagnostic::new(Severity::Error, CODE, "oops");
        assert_eq!(d.severity, Severity::Error);
        assert_eq!(d.code, CODE);
        assert_eq!(d.message, "oops");
        assert!(d.primary_span.is_none());
        assert!(d.notes.is_empty());
    }

    #[test]
    fn builders_chain() {
        let span = Span::new(FileId(0), ByteRange::new(0, 5));
        let d = Diagnostic::new(Severity::Warning, CODE, "msg")
            .with_primary_span(span)
            .with_note(DiagnosticNote::new("see also").with_span(span));
        assert_eq!(d.primary_span, Some(span));
        assert_eq!(d.notes.len(), 1);
        assert_eq!(d.notes[0].message, "see also");
        assert_eq!(d.notes[0].span, Some(span));
    }
}
