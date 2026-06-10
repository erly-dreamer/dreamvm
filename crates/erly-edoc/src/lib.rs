//! Scanner for legacy EDoc comment blocks in Erlang source.
//!
//! Walks source text, finds `%%` comment blocks, splits them on `@<tag>`
//! markers, and produces typed `DocSection` values with each tag's raw body
//! text and source span. The output gives doc-generators, LSP hover
//! providers, and documentation-completeness linters structured access to
//! EDoc tag content without re-implementing the line-by-line scanning from
//! `edoc_tags.erl`.
//!
//! # Entry point
//!
//! ```
//! # use erly_edoc::{extract_docs, DocSections};
//! let src = "%% @doc Does the thing.\n%% @since 1.0\nfoo() -> ok.\n";
//! let sections = extract_docs(src);
//! assert_eq!(sections.sections.len(), 1);
//! assert_eq!(sections.sections[0].tags.len(), 2);
//! ```
//!
//! # What this crate does NOT do
//!
//! - Parse XHTML / Markdown tag bodies (consumer choice).
//! - Expand `{@module}` / `{@link}` / `{@version}` macros.
//! - Re-parse `@spec` / `@type` bodies into typed shapes.
//! - Correlate tags with their adjacent function or module forms.
//! - Read OTP 27+ `-doc` attribute forms (a separate crate).
//!
//! Layer 3 per ADR 0001. Sans-io per ADR 0002. No library dependencies
//! (std-only). No `unsafe`.
//!
//! See `docs/crates/erly-edoc.md` for the full scope, performance budget,
//! test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod scanner;
mod types;

pub use types::{DocSection, DocSections, EdocTag, TagName};

use scanner::is_tag_name_initial;

/// Extract EDoc comment blocks from Erlang source text.
///
/// Walks `source` line by line, identifies `%%`-prefixed comment blocks, and
/// splits each block on `@<tag>` markers. Returns a [`DocSections`] containing
/// one [`DocSection`] per comment block that had at least one EDoc tag.
///
/// Blocks with no recognised tag are skipped; consumers wanting raw comment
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

/// Cheap format-detection probe per ADR 0018.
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
