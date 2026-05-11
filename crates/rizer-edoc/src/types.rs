//! Core types: `DocSections`, `DocSection`, `EdocTag`, `TagName`.

/// A collection of EDoc doc sections extracted from one Erlang source file.
///
/// Only comment blocks that contain at least one EDoc tag are included;
/// blocks with no recognised tag are skipped. Consumers wanting raw comment
/// text walk the source themselves (e.g. via `rizer-source`).
#[derive(Debug, Clone, PartialEq)]
pub struct DocSections {
    /// EDoc comment blocks, in source order.
    pub sections: Vec<DocSection>,
}

/// A contiguous block of `%%` comment lines that contains at least one EDoc
/// tag.
///
/// The block boundaries are the first and last `%%` lines in the sequence,
/// not the surrounding code or blank lines.
#[derive(Debug, Clone, PartialEq)]
pub struct DocSection {
    /// Line of the first `%%` line in this section (1-based).
    pub start_line: u32,
    /// Line of the last `%%` line in this section (1-based, inclusive).
    /// Equals `start_line` for single-line sections.
    pub end_line: u32,
    /// Free-form prose preceding the first tag in the section.
    ///
    /// Typically the `@doc` text when written without an explicit `@doc`
    /// marker, or the body of a single-tag-less block. Empty for sections
    /// that start immediately with a tag marker.
    pub leading_body: String,
    /// Tags found within the section, in source order.
    pub tags: Vec<EdocTag>,
}

/// A single EDoc tag within a comment block.
#[derive(Debug, Clone, PartialEq)]
pub struct EdocTag {
    /// The known tag name, or `Unknown` for tags not in the canonical set.
    ///
    /// Aliases are normalised: `@return` becomes `Returns`, `@TODO` becomes
    /// `Todo`.
    pub name: TagName,
    /// Raw text following the tag marker.
    ///
    /// Leading whitespace on the first line is stripped; each continuation
    /// line has its leading `%%` prefix and adjacent whitespace stripped.
    /// Blank lines inside the body are preserved as empty `\n`-separated
    /// entries. The body does NOT have a trailing newline.
    pub body: String,
    /// Source line of the `@<tag>` marker (1-based).
    pub line: u32,
}

/// A known EDoc tag name, or an unknown catch-all.
///
/// The closed set of 22 known tags mirrors `edoc_tags:tags/0` from OTP.
/// Aliases (`@return` -> `Returns`, `@TODO` -> `Todo`) are normalised to
/// their canonical variant at parse time.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TagName {
    /// `@author`
    Author,
    /// `@copyright`
    Copyright,
    /// `@deprecated`
    Deprecated,
    /// `@doc`
    Doc,
    /// `@docfile`
    Docfile,
    /// `@end`
    End,
    /// `@equiv`
    Equiv,
    /// `@headerfile`
    Headerfile,
    /// `@hidden`
    Hidden,
    /// `@param`
    Param,
    /// `@private`
    Private,
    /// `@reference`
    Reference,
    /// `@returns` (also matched by the `@return` alias)
    Returns,
    /// `@see`
    See,
    /// `@since`
    Since,
    /// `@spec`
    Spec,
    /// `@throws`
    Throws,
    /// `@title`
    Title,
    /// `@todo` (also matched by the `@TODO` alias)
    Todo,
    /// `@type`
    Type,
    /// `@version`
    Version,
    /// A tag whose name was not in the canonical set.
    ///
    /// The raw name string is preserved verbatim. EDoc itself emits a warning
    /// for unknown tags but does not fail; we surface them so consumers can
    /// decide what to do.
    Unknown(String),
}

impl TagName {
    /// Canonical lowercase tag-name string.
    ///
    /// For known variants this is the canonical EDoc name (e.g. `"returns"`
    /// not `"return"`). For `Unknown(s)`, the stored string is returned
    /// verbatim.
    pub fn as_str(&self) -> &str {
        match self {
            TagName::Author => "author",
            TagName::Copyright => "copyright",
            TagName::Deprecated => "deprecated",
            TagName::Doc => "doc",
            TagName::Docfile => "docfile",
            TagName::End => "end",
            TagName::Equiv => "equiv",
            TagName::Headerfile => "headerfile",
            TagName::Hidden => "hidden",
            TagName::Param => "param",
            TagName::Private => "private",
            TagName::Reference => "reference",
            TagName::Returns => "returns",
            TagName::See => "see",
            TagName::Since => "since",
            TagName::Spec => "spec",
            TagName::Throws => "throws",
            TagName::Title => "title",
            TagName::Todo => "todo",
            TagName::Type => "type",
            TagName::Version => "version",
            TagName::Unknown(s) => s.as_str(),
        }
    }
}
