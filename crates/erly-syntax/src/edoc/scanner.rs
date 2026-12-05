//! Line-walking EDoc comment scanner.
//!
//! Mirrors the tag-name recognition rules from
//! `edoc_tags:scan_tag/5` and `scan_tag_1/5` in
//! OTP `lib/edoc/src/edoc_tags.erl` (lines 149-173).
//!
//! ## Comment-style classification
//!
//! OTP processes all `%`-prefixed lines uniformly via
//! `edoc_extract:remove_percent_chars/1` (lines 534-536): each leading `%`
//! is replaced by a space, then `scan_lines` strips leading whitespace and
//! looks for a tag marker. The erly-syntax edoc scanner mirrors this:
//!
//! - `%`, `%%`, `%%%`, ... -- all EDoc-eligible; each leading `%` becomes a
//!   space, then the result is scanned for `@<tag>` markers.
//! - Code or blank line -- closes any open block.
//!
//! ## Tag-name characters (per `edoc_tags.erl` lines 149-171)
//!
//! At block start (no tag open yet, OTP's `scan_tag`), the first character
//! after `@` must be:
//!   - ASCII lowercase (`a`-`z`), uppercase (`A`-`Z`), or `_`.
//!   - Latin-1 high byte in the range 0xC0-0xFF, excluding 0xD7 (`x` /
//!     multiplication sign) and 0xF7 (`/` / division sign).
//!
//! Subsequent characters may additionally be ASCII digits (`0`-`9`).
//!
//! The first non-name character after `@<name>` must be whitespace
//! (space or tab), a colon (`:`), or end-of-line; anything else is not
//! a valid tag.
//!
//! ## Continuation context (per `edoc_tags.erl` lines 196-211)
//!
//! Once a tag is open, OTP switches to `scan_tag_lines`. Two independent
//! mechanisms can close the current tag and start a new one:
//!
//! 1. `@`+LETTER (a-z/A-Z/Latin1) per lines 201-208. STRICTER than the
//!    block-start rule: no `_` arm and no digit arm, so `@_foo`, `@9x`,
//!    bare `@`, and `@@` fall through to the catch-all and become body
//!    text.
//! 2. A line beginning with `TODO:` per line 210. Distinct from the
//!    `@`+LETTER mechanism; the block-start counterpart at line 142
//!    behaves the same. erly recognizes this shorthand directly and
//!    preserves the body text following the colon.
//!
//! The catch-all preserves the original (percent-removed) line's leading
//! whitespace, where each leading `%` was converted to a space by
//! `remove_percent_chars`.

use crate::edoc::types::{DocSection, DocSections, EdocTag, TagName};

/// Extract all EDoc comment blocks from `source`.
///
/// Returns a `DocSections` containing only blocks with at least one EDoc tag,
/// in source order. Comment blocks with no tag are skipped. Non-comment lines
/// and blank lines close any open block. All `%`-prefixed lines are
/// EDoc-eligible (each leading `%` is replaced by a space before scanning,
/// matching OTP's `edoc_extract:remove_percent_chars/1`).
pub fn extract_docs(source: &str) -> DocSections {
    let mut sections: Vec<DocSection> = Vec::new();

    // Accumulated state for the current open comment block.
    let mut block_start: Option<u32> = None;
    let mut block_end: u32 = 0;
    let mut leading_body: String = String::new();
    let mut tags: Vec<EdocTag> = Vec::new();
    // The body of the tag currently being assembled (index into `tags`).
    let mut current_tag_idx: Option<usize> = None;

    for (zero_idx, line) in source.lines().enumerate() {
        let line_no = (zero_idx + 1) as u32;
        let trimmed = line.trim_start();

        if trimmed.starts_with('%') {
            // All %-prefixed lines are EDoc-eligible per OTP's
            // `edoc_extract:remove_percent_chars/1` (lines 534-536): each
            // leading `%` is replaced by a space, then `scan_lines` strips
            // leading whitespace and looks for a tag marker. Count the leading
            // `%` chars, advance past them, and let the existing parser handle
            // the rest.
            let percent_count = trimmed.bytes().take_while(|&b| b == b'%').count();
            let after_percents = &trimmed[percent_count..];
            // OTP's `remove_percent_chars/1` (edoc_extract.erl:535-536) turns
            // each leading `%` into a space, yielding `(" " * N) ++ after`. For
            // a tag-marker decision, `scan_lines` / `scan_tag_lines`
            // (edoc_tags.erl:139-143,197-200) skip only spaces and tabs before
            // looking for `@`, so the decision works off the space/tab-stripped
            // remainder; other whitespace leaves the line as ordinary text.
            let after_prefix = after_percents.trim_start_matches([' ', '\t']);

            if block_start.is_none() {
                block_start = Some(line_no);
            }
            block_end = line_no;

            match classify_comment_line(after_prefix, current_tag_idx.is_some()) {
                LineRole::Opens(tag_name, body_start) => {
                    // body_start is the rest of the opening line after the
                    // separator; OTP's `scan_tag_2` consumes exactly one
                    // separator char and keeps the remainder verbatim as the
                    // tag's first body line. The opening line counts as that
                    // first body line even when the remainder is empty
                    // (`append_lines` joins continuations onto it).
                    let new_tag = EdocTag {
                        name: tag_name,
                        body: body_start.to_owned(),
                        line: line_no,
                    };
                    tags.push(new_tag);
                    current_tag_idx = Some(tags.len() - 1);
                }
                LineRole::ClosesAndDrops => {
                    // OTP's `scan_tag_lines` closed the current tag on the
                    // `@`+LETTER classification alone; the marker then failed
                    // full validation and the catch-all dropped the line. No
                    // tag is open afterwards.
                    current_tag_idx = None;
                }
                LineRole::Continuation => match current_tag_idx {
                    Some(idx) => {
                        // Inside an open tag, OTP's `scan_tag_lines` catch-all
                        // (edoc_tags.erl:211) appends the ORIGINAL line `S`
                        // (post-`remove_percent_chars`, leading whitespace
                        // PRESERVED), joined to the accumulated body with a
                        // newline (`append_lines`, edoc_tags.erl:215-224). The
                        // opening line is always that first body line, even
                        // when the text after the separator was empty, so
                        // every continuation prepends the newline. Each
                        // leading `%` became a space, so this appends
                        // `(" " * percent_count) ++ after_percents`; an empty
                        // `%%` line thus contributes "  " (two spaces).
                        let body = &mut tags[idx].body;
                        body.reserve(1 + percent_count + after_percents.len());
                        body.push('\n');
                        push_spaces(body, percent_count);
                        body.push_str(after_percents);
                    }
                    None if tags.is_empty() => {
                        // Pre-tag leading prose. OTP's `scan_lines` catch-all
                        // (edoc_tags.erl:143) drops untagged lines; erly's
                        // `leading_body` is an erly-specific convenience that
                        // keeps only the prose before the block's first tag,
                        // whitespace-stripped.
                        if !leading_body.is_empty() {
                            leading_body.push('\n');
                        }
                        leading_body.push_str(after_percents.trim_start());
                    }
                    None => {
                        // Untagged line in a block that already produced a
                        // tag (e.g. after a dropped marker): not leading
                        // prose, so drop it like OTP's catch-all does.
                    }
                },
            }
        } else {
            // Non-% line (code, blank): close any open block.
            if block_start.is_some() {
                commit_block(
                    &mut sections,
                    block_start.take().unwrap(),
                    block_end,
                    &mut leading_body,
                    &mut tags,
                    &mut current_tag_idx,
                );
            }
        }
    }

    // Commit the last block if the file ends while inside a comment.
    if block_start.is_some() {
        commit_block(
            &mut sections,
            block_start.take().unwrap(),
            block_end,
            &mut leading_body,
            &mut tags,
            &mut current_tag_idx,
        );
    }

    DocSections { sections }
}

fn push_spaces(out: &mut String, mut count: usize) {
    const SPACES: &str = "                                ";
    while count >= SPACES.len() {
        out.push_str(SPACES);
        count -= SPACES.len();
    }
    out.push_str(&SPACES[..count]);
}

/// Commit an accumulated block into `sections` if it contains at least one tag.
fn commit_block(
    sections: &mut Vec<DocSection>,
    start_line: u32,
    end_line: u32,
    leading_body: &mut String,
    tags: &mut Vec<EdocTag>,
    current_tag_idx: &mut Option<usize>,
) {
    if !tags.is_empty() {
        sections.push(DocSection {
            start_line,
            end_line,
            leading_body: std::mem::take(leading_body),
            tags: std::mem::take(tags),
        });
    } else {
        leading_body.clear();
    }
    *current_tag_idx = None;
}

/// Try to parse an EDoc tag marker at the start of `s`.
///
/// `s` is the content of a `%`-prefixed comment line after stripping the
/// leading `%` run and the following space/tab run.
///
/// Returns `Some((TagName, rest))` where `rest` is the tag body text on the
/// same line (may be empty), or `None` if the line does not start a tag.
///
/// Mirrors `edoc_tags:scan_tag/5` and `scan_tag_2/5` from OTP.
fn parse_tag_marker(s: &str) -> Option<(TagName, &str)> {
    let s = s.strip_prefix('@')?;

    // The first character must be a valid initial tag-name char.
    let mut chars = s.char_indices();
    let (_, first_ch) = chars.next()?;
    if !is_tag_name_initial(first_ch) {
        return None;
    }

    // Scan subsequent tag-name characters. The span ends at the first
    // non-name character (whose byte index becomes the end), or at the
    // string end; it starts at the validated first character, so it is
    // never empty.
    let mut name_end = first_ch.len_utf8();
    for (byte_idx, ch) in chars {
        if is_tag_name_continuation(ch) {
            name_end = byte_idx + ch.len_utf8();
        } else {
            name_end = byte_idx;
            break;
        }
    }
    let raw_name = &s[..name_end];
    let rest = &s[name_end..];

    // The character after the name must be whitespace, colon, or end-of-line.
    // OTP's `scan_tag_2` (edoc_tags.erl:177-186) consumes exactly ONE separator
    // character and passes the remainder verbatim to `scan_tag_lines`. Any
    // further leading whitespace in the body belongs to the body text and must
    // be preserved.
    let after_sep = match rest.chars().next() {
        None => rest, // end of line -- body is empty
        Some(' ') | Some('\t') | Some(':') => &rest[1..],
        _ => return None, // not a valid tag delimiter
    };
    let body_start = after_sep;

    let tag_name = resolve_tag_name(raw_name);
    Some((tag_name, body_start))
}

/// What `extract_docs` does with a comment line's content after the percent
/// prefix and the following space/tab run are stripped.
enum LineRole<'a> {
    /// The line opens this tag; the payload is the body text following the
    /// tag name's one separator character.
    Opens(TagName, &'a str),
    /// The line closed the current tag per OTP's continuation
    /// classification, but the marker itself failed full validation; OTP's
    /// catch-all then drops the line and leaves no tag open
    /// (edoc_tags.erl:149-186 reached from `scan_tag_lines`).
    ClosesAndDrops,
    /// The line is not a marker: continuation body text of the open tag,
    /// pre-tag prose while the block has no tags yet, or an untagged line
    /// in a block that already produced a tag, which the caller discards
    /// like OTP's catch-all.
    Continuation,
}

/// Classify a comment line for `extract_docs`.
///
/// Mirrors OTP's two distinct scanning contexts (`edoc_tags.erl`):
///
/// - No tag open yet (`scan_lines`, lines 136-158): a `TODO:` line or a
///   fully valid `@`-marker opens a tag; the initial name character may
///   also be `_` here. Anything else is prose while the block has no tags
///   yet (erly keeps it in `leading_body`, where OTP's catch-all drops it,
///   an erly convenience); once the block has produced a tag, untagged
///   lines are discarded.
/// - A tag is open (`scan_tag_lines`, lines 196-211): a line beginning
///   `TODO:` or `@`+LETTER (per `is_continuation_tag_initial`; no `_` arm,
///   no digit arm) closes the current tag BEFORE the marker is validated.
///   `TODO:` always opens the new tag. An `@`+LETTER marker that then
///   fails full validation drops the line entirely. Everything else
///   (`@_foo`, `@9x`, bare `@`, `@@`) stays body text per the catch-all
///   at line 211.
fn classify_comment_line(s: &str, tag_open: bool) -> LineRole<'_> {
    if let Some(body_start) = s.strip_prefix("TODO:") {
        return LineRole::Opens(TagName::Todo, body_start);
    }
    match tag_open {
        false => match parse_tag_marker(s) {
            Some((name, body_start)) => LineRole::Opens(name, body_start),
            None => LineRole::Continuation,
        },
        true => {
            let closes_current = s
                .strip_prefix('@')
                .and_then(|after_at| after_at.chars().next())
                .is_some_and(is_continuation_tag_initial);
            if !closes_current {
                return LineRole::Continuation;
            }
            match parse_tag_marker(s) {
                Some((name, body_start)) => LineRole::Opens(name, body_start),
                None => LineRole::ClosesAndDrops,
            }
        }
    }
}

/// True if `ch` is a valid first character of an EDoc tag name at block start
/// (no tag open yet).
///
/// Per `edoc_tags:scan_tag/5` lines 149-158:
/// - ASCII lowercase: `a`-`z`
/// - ASCII uppercase: `A`-`Z`
/// - Underscore: `_`
/// - Latin-1 high bytes: 0xC0-0xFF excluding 0xD7 and 0xF7
pub(crate) fn is_tag_name_initial(ch: char) -> bool {
    is_continuation_tag_initial(ch) || ch == '_'
}

/// True if `ch` may open a NEW tag while a tag is already open (continuation
/// context).
///
/// Per the new-tag arms of `edoc_tags:scan_tag_lines/7` (edoc_tags.erl:
/// 201-208): a letter or Latin-1 high byte only -- NO underscore (and no
/// digit). This is the sole difference from `is_tag_name_initial`.
fn is_continuation_tag_initial(ch: char) -> bool {
    match ch {
        'a'..='z' | 'A'..='Z' => true,
        _ => {
            let c = ch as u32;
            (0xC0..=0xFF).contains(&c) && c != 0xD7 && c != 0xF7
        }
    }
}

/// True if `ch` is valid as a non-initial character in an EDoc tag name.
///
/// Per `edoc_tags:scan_tag_1/5` lines 161-171: same as initial plus
/// ASCII digits `0`-`9`.
fn is_tag_name_continuation(ch: char) -> bool {
    match ch {
        'a'..='z' | 'A'..='Z' | '_' | '0'..='9' => true,
        _ => {
            let c = ch as u32;
            (0xC0..=0xFF).contains(&c) && c != 0xD7 && c != 0xF7
        }
    }
}

/// Map a raw tag-name string to its canonical `TagName` variant.
///
/// Applies the alias table from `edoc_tags:aliases/1`:
/// - `"return"` -> `TagName::Returns`
/// - `"TODO"` -> `TagName::Todo`
fn resolve_tag_name(name: &str) -> TagName {
    match name {
        "author" => TagName::Author,
        "copyright" => TagName::Copyright,
        "deprecated" => TagName::Deprecated,
        "doc" => TagName::Doc,
        "docfile" => TagName::Docfile,
        "end" => TagName::End,
        "equiv" => TagName::Equiv,
        "headerfile" => TagName::Headerfile,
        "hidden" => TagName::Hidden,
        "param" => TagName::Param,
        "private" => TagName::Private,
        "reference" => TagName::Reference,
        "returns" | "return" => TagName::Returns,
        "see" => TagName::See,
        "since" => TagName::Since,
        "spec" => TagName::Spec,
        "throws" => TagName::Throws,
        "title" => TagName::Title,
        "TODO" | "todo" => TagName::Todo,
        "type" => TagName::Type,
        "version" => TagName::Version,
        other => TagName::Unknown(other.to_owned()),
    }
}
