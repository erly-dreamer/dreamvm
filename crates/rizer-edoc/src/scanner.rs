//! Line-walking EDoc comment scanner.
//!
//! Mirrors the tag-name recognition rules from
//! `edoc_tags:scan_tag/5` and `scan_tag_1/5` in
//! `~/github/erlang/otp/lib/edoc/src/edoc_tags.erl` (lines 149-173).
//!
//! ## Comment-style classification
//!
//! OTP processes all `%`-prefixed lines uniformly via
//! `edoc_extract:remove_percent_chars/1` (lines 534-536): each leading `%`
//! is replaced by a space, then `scan_lines` strips leading whitespace and
//! looks for a tag marker. rizer-edoc mirrors this:
//!
//! - `%`, `%%`, `%%%`, ... -- all EDoc-eligible; each leading `%` becomes a
//!   space, then the result is scanned for `@<tag>` markers.
//! - Code or blank line -- closes any open block.
//!
//! ## Tag-name characters (per `edoc_tags.erl` lines 149-171)
//!
//! The first character after `@` must be:
//!   - ASCII lowercase (`a`-`z`), uppercase (`A`-`Z`), or `_`.
//!   - Latin-1 high byte in the range 0xC0-0xFF, excluding 0xD7 (`x` /
//!     multiplication sign) and 0xF7 (`/` / division sign).
//!
//! Subsequent characters may additionally be ASCII digits (`0`-`9`).
//!
//! The first non-name character after `@<name>` must be whitespace
//! (space or tab), a colon (`:`), or end-of-line; anything else is not
//! a valid tag.

use crate::types::{DocSection, DocSections, EdocTag, TagName};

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
            // Each `%` would have become a space in OTP; stripping that leading
            // whitespace (as OTP's scan_lines does) is equivalent to
            // trim_start on the post-replacement string.
            let after_prefix = after_percents.trim_start();

            if block_start.is_none() {
                block_start = Some(line_no);
            }
            block_end = line_no;

            // Per `edoc_tags:scan_lines/4` line 142, a line starting with
            // `TODO:` (no `@`) is treated as equivalent to `@TODO`. Synthesise
            // the `@` prefix so the same parser handles both shapes.
            let tag_input_owned;
            let tag_input = if after_prefix.starts_with("TODO:") {
                tag_input_owned = format!("@{after_prefix}");
                tag_input_owned.as_str()
            } else {
                after_prefix
            };

            // Check if this line opens a new tag.
            if let Some((tag_name, body_start)) = parse_tag_marker(tag_input) {
                // Finalise the previous tag or leading_body entry.
                // (body_start is the rest of the line after the separator)
                let tag_line = line_no;
                let initial_body = body_start.to_owned();

                let new_tag = EdocTag {
                    name: tag_name,
                    body: initial_body,
                    line: tag_line,
                };
                tags.push(new_tag);
                current_tag_idx = Some(tags.len() - 1);
            } else {
                // Continuation line: append to the current tag body or
                // leading_body.
                let content = after_prefix;
                match current_tag_idx {
                    Some(idx) => {
                        if !tags[idx].body.is_empty() {
                            tags[idx].body.push('\n');
                        }
                        tags[idx].body.push_str(content);
                    }
                    None => {
                        if !leading_body.is_empty() {
                            leading_body.push('\n');
                        }
                        leading_body.push_str(content);
                    }
                }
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
            leading_body: leading_body.clone(),
            tags: tags.clone(),
        });
    }
    leading_body.clear();
    tags.clear();
    *current_tag_idx = None;
}

/// Try to parse an EDoc tag marker at the start of `s`.
///
/// `s` is the content of a `%%` line after stripping the `%%` prefix and
/// leading whitespace.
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

    // Scan subsequent tag-name characters.
    let mut name_end = first_ch.len_utf8();
    for (byte_idx, ch) in chars {
        if is_tag_name_continuation(ch) {
            name_end = byte_idx + ch.len_utf8();
        } else {
            name_end = byte_idx;
            break;
        }
    }
    // If we consumed the whole string, name_end was set to the last char's
    // end via the in-loop update; handle the off-by-one correctly.
    // Actually the loop exits when we hit a non-name char OR exhausts the
    // string. If the string was fully consumed, `name_end` holds the end of
    // the last continuation char.
    let raw_name = &s[..name_end];
    if raw_name.is_empty() {
        return None;
    }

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

/// True if `ch` is a valid first character of an EDoc tag name.
///
/// Per `edoc_tags:scan_tag/5` lines 149-157:
/// - ASCII lowercase: `a`-`z`
/// - ASCII uppercase: `A`-`Z`
/// - Underscore: `_`
/// - Latin-1 high bytes: 0xC0-0xFF excluding 0xD7 and 0xF7
fn is_tag_name_initial(ch: char) -> bool {
    match ch {
        'a'..='z' | 'A'..='Z' | '_' => true,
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
