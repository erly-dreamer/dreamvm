//! Scan legacy EDoc comment blocks in Erlang source and split them into
//! typed tag values.
//!
//! Walk source text, find `%`-prefixed comment blocks, split them on
//! `@<tag>` markers, and produce typed [`DocSection`] values with each tag's
//! raw body text and source span. The output gives doc generators, LSP hover
//! providers, and documentation-completeness linters structured access to
//! EDoc tag content without re-implementing the line-by-line scanning from
//! OTP's `edoc_tags` module.
//!
//! ## Quick start
//!
//! ```
//! use erly_syntax::edoc::extract_docs;
//!
//! let src = "%% @doc Does the thing.\n%% @since 1.0\nfoo() -> ok.\n";
//! let sections = extract_docs(src);
//! assert_eq!(sections.sections.len(), 1);
//! assert_eq!(sections.sections[0].tags.len(), 2);
//! ```
//!
//! ## Background
//!
//! EDoc is Erlang's legacy inline documentation format. Tags such as
//! `@doc`, `@param`, and `@since` are written inside `%`-prefixed comment
//! lines above modules and functions. OTP 27 introduced the `-doc` module
//! attribute as a successor; this crate handles the legacy comment form
//! only.
//!
//! If you are coming from Rust and have not worked with EDoc: the tags
//! are roughly the Erlang equivalent of rustdoc `///` sections, but the
//! tag grammar lives inside the comment text rather than in the comment
//! delimiter, so extracting structured content needs a scanner rather
//! than a token split.
//!
//! ## Main entry points
//!
//! - [`extract_docs`] - scan source text and return every EDoc block.
//! - [`probe`] - cheap, allocation-free check for whether a file holds
//!   any plausible EDoc tag. Useful when filtering many files before
//!   running the full scanner.
//! - [`DocSections`] - the collection returned by [`extract_docs`].
//! - [`DocSection`] - one contiguous comment block, with its tags and
//!   any free-form prose preceding the first tag.
//! - [`EdocTag`] - one tag (`@doc`, `@param`, ...) with its raw body
//!   text and source line.
//! - [`TagName`] - the known-tag enum; tags outside the canonical set
//!   surface as [`TagName::Unknown`] with the raw name preserved.
//!
//! ## Related crates
//!
//! - `erly-source` - tree-sitter source parsing for Erlang, Elixir, and
//!   Gleam, for raw comment text and code structure.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. No library
//! dependencies (std-only). No `unsafe`.
//!
//! This crate scans and splits tag text. It does not:
//!
//! - Parse XHTML or Markdown tag bodies (caller choice).
//! - Expand `{@module}` / `{@link}` / `{@version}` macros.
//! - Re-parse `@spec` or `@type` bodies into typed shapes.
//! - Correlate tags with their adjacent function or module forms.
//! - Read OTP 27+ `-doc` module attributes (this crate scans `%`
//!   comment blocks only; a `-doc` attribute parses as a wildcard
//!   attribute in `erly_syntax::erl_ast`).

mod scanner;
mod types;

pub use types::{DocSection, DocSections, EdocTag, TagName};

use scanner::is_tag_name_initial;

/// Extract EDoc comment blocks from Erlang source text.
///
/// Walks `source` line by line, identifies `%`-prefixed comment blocks, and
/// splits each block on `@<tag>` markers. Returns a [`DocSections`] containing
/// one [`DocSection`] per comment block that had at least one EDoc tag.
///
/// Blocks with no recognised tag are skipped; callers wanting raw comment
/// text should walk the source directly (e.g. via `erly-source`).
///
/// # Tag-name recognition
///
/// Mirrors `edoc_tags:scan_tag/5` from OTP. Valid initial characters:
/// ASCII lowercase, uppercase, `_`, and latin-1 high bytes (0xC0-0xFF
/// excluding 0xD7 and 0xF7). Digits are allowed from the second character on.
///
/// # Comment style
///
/// All `%`-prefixed lines are EDoc-eligible. OTP's
/// `edoc_extract:remove_percent_chars/1` (lines 534-536) replaces each
/// leading `%` with a space regardless of count, so `%`, `%%`, and `%%%`
/// lines are processed identically. Non-comment lines and blank lines close
/// any open block.
///
/// # Aliases
///
/// `@return` is normalised to [`TagName::Returns`]. `@TODO` is normalised to
/// [`TagName::Todo`].
pub fn extract_docs(source: &str) -> DocSections {
    scanner::extract_docs(source)
}

/// Cheap format-detection probe.
///
/// Structural prefilter: walks `source` line by line, looking for a `%`
/// comment whose content (after stripping the leading `%` run and any
/// adjacent whitespace) opens with either `TODO:` or `@` followed by a
/// valid tag-name initial character. Returns `true` on the first hit.
///
/// Does not allocate, does not invoke the full scanner, and stops at the
/// first plausible tag marker. False positives are possible (e.g. an `@`
/// inside a non-doc comment); a true match requires [`extract_docs`].
///
/// Suitable as a fast pre-filter for callers scanning many files for EDoc
/// content.
pub fn probe(source: &str) -> bool {
    for line in source.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('%') {
            continue;
        }
        let after_percents = trimmed.trim_start_matches('%').trim_start();
        if after_percents.starts_with("TODO:") {
            return true;
        }
        if let Some(rest) = after_percents.strip_prefix('@')
            && let Some(c) = rest.chars().next()
            && is_tag_name_initial(c)
        {
            return true;
        }
    }
    false
}
