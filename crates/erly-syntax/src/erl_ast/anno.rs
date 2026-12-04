//! Source-position annotation type. Mirrors `erl_anno`.
//!
//! Per `erl_anno.erl`:
//! - `line()` is `non_neg_integer()`; `0` denotes "no source position".
//! - `column()` is `pos_integer()`.
//! - `location()` is `line() | {line(), column()}`; OTP models the column
//!   inside the location value, not as a property key of its own.
//! - The richer property-list shape is keyed by `location`, `file`,
//!   `generated`, `record`, `text`, `end_location`. This reader
//!   additionally accepts a standalone `column` property, an import-side
//!   extension beyond `erl_anno`'s tagged property grammar.

use std::fmt;
use std::sync::Arc;

/// Source-position annotation. Always carries a line; other fields
/// are populated when the source compiler retained them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Anno {
    /// Source line. Per `erl_anno`, `0` means "no position".
    pub line: u32,
    /// Source column, when retained by the compiler.
    pub column: Option<u32>,
    /// End location (line + optional column), per OTP 28's
    /// `set_end_location/2`.
    pub end_location: Option<EndLocation>,
    /// File path carried by the annotation's `file` property, as set by
    /// `-file` directives or `-include` boundaries. The reader stores
    /// any present `file` property verbatim; it does not compare the
    /// path against an enclosing module's `-file`, so presence here
    /// records the annotation's own filename rather than a validated
    /// divergence.
    ///
    /// OTP's filename domain admits binaries of arbitrary bytes
    /// (`file:name_all()`); this field is a UTF-8 `str`, so the reader
    /// rejects a non-UTF-8 filename binary with a typed error instead of
    /// storing a lossy path.
    pub file: Option<Arc<str>>,
    /// Compiler-generated form marker.
    pub generated: bool,
    /// Record-origin marker (Dialyzer leans on this).
    pub record: bool,
    /// Original token text when preserved.
    pub text: Option<Arc<str>>,
}

/// End-of-form location: end-line plus optional end-column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EndLocation {
    /// Source line of the form's closing token.
    pub line: u32,
    /// Source column of the form's closing token, when retained.
    /// Positive per `erl_anno`, like `Anno`'s column.
    pub column: Option<u32>,
}

impl Default for Anno {
    /// Construct a zero-line annotation (line `0` denotes "no source
    /// position" per `erl_anno`).
    fn default() -> Self {
        Self::new(0)
    }
}

impl Anno {
    /// Construct an annotation carrying only a line number.
    pub fn new(line: u32) -> Self {
        Self {
            line,
            column: None,
            end_location: None,
            file: None,
            generated: false,
            record: false,
            text: None,
        }
    }

    /// Set the column.
    ///
    /// This builder is a permissive DTO setter: it stores the value as
    /// given. Per `erl_anno`, columns are `pos_integer()`; decoded ANNO
    /// terms are validated by the reader (`AnnoError::BadColumn`), so a
    /// zero column in a hand-built `Anno` is a construction-contract
    /// violation, not something the type re-checks.
    pub fn with_column(mut self, column: u32) -> Self {
        self.column = Some(column);
        self
    }

    /// Set the end location.
    pub fn with_end_location(mut self, end: EndLocation) -> Self {
        self.end_location = Some(end);
        self
    }

    /// Set the file path.
    pub fn with_file(mut self, file: String) -> Self {
        self.file = Some(file.into());
        self
    }

    /// Set the `generated` flag (compiler-generated form marker).
    pub fn with_generated(mut self, generated: bool) -> Self {
        self.generated = generated;
        self
    }

    /// Set the `record` flag (record-origin marker; Dialyzer leans
    /// on this).
    pub fn with_record(mut self, record: bool) -> Self {
        self.record = record;
        self
    }

    /// Set the original token text.
    pub fn with_text(mut self, text: String) -> Self {
        self.text = Some(text.into());
        self
    }
}

impl fmt::Display for Anno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.column, &self.file) {
            (Some(col), Some(file)) => write!(f, "{file}:{}:{col}", self.line),
            (Some(col), None) => write!(f, "{}:{col}", self.line),
            (None, Some(file)) => write!(f, "{file}:{}", self.line),
            (None, None) => write!(f, "{}", self.line),
        }
    }
}

/// Errors produced while decoding an absform ANNO term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnoError {
    /// Line value is negative. The pre-OTP-19 "negative-line means
    /// generated" convention is outside our supported OTP 23+ range.
    NegativeLine {
        /// The offending value.
        value: i64,
    },
    /// Line value did not fit in `u32`.
    LineOutOfRange {
        /// The offending value.
        value: i64,
    },
    /// Column value was zero, negative, or outside `u32`; per
    /// `erl_anno`, columns are positive integers.
    BadColumn {
        /// The offending value.
        value: i64,
    },
    /// The ANNO term had a shape we did not recognise (not an
    /// integer, not a `{Line, Column}` tuple, not a property list).
    UnrecognisedShape,
    /// A property-list entry had a malformed shape.
    BadProperty {
        /// Property tag.
        key: &'static str,
    },
}

impl fmt::Display for AnnoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnnoError::NegativeLine { value } => {
                write!(f, "negative line value {value} (pre-OTP-19 convention)")
            }
            AnnoError::LineOutOfRange { value } => {
                write!(f, "line value {value} does not fit in u32")
            }
            AnnoError::BadColumn { value } => {
                write!(f, "column value {value} is not a valid positive column")
            }
            AnnoError::UnrecognisedShape => f.write_str("unrecognised ANNO shape"),
            AnnoError::BadProperty { key } => {
                write!(f, "malformed property `{key}` in ANNO term")
            }
        }
    }
}

impl std::error::Error for AnnoError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_shares_file_and_text_storage() {
        let original = Anno::new(12)
            .with_file("src/example.erl".to_owned())
            .with_text("example_token".to_owned());
        let cloned = original.clone();

        assert!(Arc::ptr_eq(
            original.file.as_ref().expect("file"),
            cloned.file.as_ref().expect("file")
        ));
        assert!(Arc::ptr_eq(
            original.text.as_ref().expect("text"),
            cloned.text.as_ref().expect("text")
        ));
    }
}
