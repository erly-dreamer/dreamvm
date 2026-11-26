//! Core types: `DocAttributes`, `DocAttribute`, `AttributeName`, `AttributeBody`.

use crate::ByteRange;

/// A collection of ExDoc module-attribute calls extracted from one Elixir source file.
///
/// Only the four documentation-bearing attribute names (`@doc`, `@moduledoc`,
/// `@typedoc`, `@spec`) are included. All other `@<name>` attributes are silently
/// skipped. Attributes are returned in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocAttributes {
    /// Each documentation-bearing module-attribute call, in source order.
    pub attributes: Vec<DocAttribute>,
}

/// A single ExDoc module-attribute call.
///
/// Each record corresponds to one `unary_operator(@) > call(...)` node in the
/// tree-sitter parse whose identifier text is one of the four recognised names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocAttribute {
    /// The attribute name. Always one of the four recognised names.
    pub name: AttributeName,
    /// The shape of the attribute's argument.
    pub body: AttributeBody,
    /// Source line of the `@` marker (1-based).
    pub start_line: u32,
    /// Source line of the attribute call's end position (1-based).
    ///
    /// This is the one-based row of the parsed node's exclusive end point,
    /// which coincides with the last occupied source line for the attribute
    /// shapes this scanner recognises. Equals `start_line` for single-line
    /// attributes; greater for heredocs.
    pub end_line: u32,
    /// Byte range of the full `unary_operator` node (from `@` through the last
    /// byte of the argument).
    pub span: ByteRange,
}

/// One of the four recognised ExDoc module-attribute names.
///
/// Only these names are surfaced; other `@<name>` attributes are skipped.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AttributeName {
    /// `@doc`
    Doc,
    /// `@moduledoc`
    Moduledoc,
    /// `@typedoc`
    Typedoc,
    /// `@spec`
    Spec,
}

impl AttributeName {
    /// Canonical lowercase attribute-name string.
    ///
    /// - `AttributeName::Doc` -> `"doc"`
    /// - `AttributeName::Moduledoc` -> `"moduledoc"`
    /// - `AttributeName::Typedoc` -> `"typedoc"`
    /// - `AttributeName::Spec` -> `"spec"`
    pub fn as_str(&self) -> &str {
        match self {
            AttributeName::Doc => "doc",
            AttributeName::Moduledoc => "moduledoc",
            AttributeName::Typedoc => "typedoc",
            AttributeName::Spec => "spec",
        }
    }
}

/// The shape of an ExDoc module-attribute's argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributeBody {
    /// String-literal argument: `@doc "text"`, `@moduledoc """heredoc"""`,
    /// `@typedoc '''heredoc'''`.
    ///
    /// Charlist arguments (`@typedoc 'charlist'`) are also recognised here as
    /// a source-tolerance measure, although the Elixir compiler itself only
    /// admits binaries (or `false`/`nil`) as documentation values.
    ///
    /// Content of the literal with quotation delimiters stripped. Heredocs
    /// have their opening header and leading indentation removed per
    /// Elixir's rule (the indentation of the closing `"""` or `'''` is
    /// stripped from every line).
    ///
    /// Escape sequences (`\n`, `\"`, `\x41`, ...) are NOT processed.
    /// Sigils (`~S"..."`, `~s"..."`) fall through to `Other`.
    String(String),
    /// `@doc false` or `@moduledoc false` -- the canonical "hide this from
    /// generated documentation" shape per ExDoc convention.
    ///
    /// The atom `:false` (explicit colon form) also maps here.
    /// `@doc true` does NOT map here; it surfaces as `Other("true")`.
    Hidden,
    /// Any other argument: keyword lists, `@spec` type signatures,
    /// complex expressions, sigils, ad-hoc shapes.
    ///
    /// Carries the raw source slice of the first argument expression, with
    /// leading and trailing whitespace stripped and internal whitespace
    /// preserved. A keyword-list argument is a single node, so all of its
    /// pairs fall inside the slice; later positional arguments of a
    /// multi-argument call are not retained.
    Other(String),
}
