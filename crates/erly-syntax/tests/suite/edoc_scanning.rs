//! Unit tests for core scanning behaviour.

use erly_syntax::edoc::{TagName, extract_docs, probe};

#[test]
fn empty_source_yields_no_sections() {
    let sections = extract_docs("");
    assert!(sections.sections.is_empty());
}

#[test]
fn source_with_no_comments_yields_no_sections() {
    let src = "foo() -> ok.\nbar() -> baz.\n";
    let sections = extract_docs(src);
    assert!(sections.sections.is_empty());
}

#[test]
fn source_with_double_percent_but_no_tags_yields_no_sections() {
    let src = "%% This is a comment with no EDoc tags.\n%% Just prose.\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert!(sections.sections.is_empty(), "expected empty: {sections:?}");
}

#[test]
fn single_doc_tag() {
    let src = "%% @doc Does the thing.\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.start_line, 1);
    assert_eq!(sec.end_line, 1);
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[0].body, "Does the thing.");
    assert_eq!(sec.tags[0].line, 1);
}

#[test]
fn multiline_doc_tag_body_joined_with_newline() {
    // OTP's `scan_tag_lines` catch-all (edoc_tags.erl:211) appends the original
    // line `S` with leading whitespace PRESERVED, where each leading `%` was
    // turned into a space by `remove_percent_chars` (edoc_extract.erl:535). The
    // continuation `%% continued here.` becomes `"  " ++ " continued here."`,
    // i.e. three leading spaces.
    let src = "%% @doc First line.\n%% continued here.\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Doc);
    assert_eq!(tag.body, "First line.\n   continued here.");
}

#[test]
fn triple_percent_lines_are_edoc_eligible() {
    // OTP's `remove_percent_chars/1` replaces each leading `%` with a space
    // regardless of count. `%%% @author Nobody` produces `   @author Nobody`;
    // after stripping leading whitespace the tag marker is found normally.
    let src = "%%% @author Nobody\n%%% @copyright 2024\n";
    let sections = extract_docs(src);
    assert_eq!(
        sections.sections.len(),
        1,
        "triple-% lines must produce a section: {sections:?}"
    );
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 2);
    assert_eq!(sec.tags[0].name, TagName::Author);
    assert_eq!(sec.tags[0].body, "Nobody");
    assert_eq!(sec.tags[1].name, TagName::Copyright);
    assert_eq!(sec.tags[1].body, "2024");
}

#[test]
fn function_header_with_two_tags_gives_one_section() {
    let src = "%% @doc foo\n%% @spec foo() -> ok\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 2);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[1].name, TagName::Spec);
}

#[test]
fn two_blocks_separated_by_blank_line_give_two_sections() {
    let src = "%% @doc block one\n\n%% @doc block two\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 2, "{sections:?}");
}

#[test]
fn two_blocks_separated_by_code_give_two_sections() {
    let src = "%% @doc block one\nfoo() -> ok.\n%% @doc block two\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 2, "{sections:?}");
}

#[test]
fn alias_return_normalises() {
    let src = "%% @return the value\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    assert_eq!(sections.sections[0].tags[0].name, TagName::Returns);
}

#[test]
fn alias_todo_uppercase_normalises() {
    let src = "%% @TODO clean this up\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    assert_eq!(sections.sections[0].tags[0].name, TagName::Todo);
}

#[test]
fn leading_whitespace_preserved_in_body() {
    // OTP's `scan_tag_2` (edoc_tags.erl:177-186) consumes exactly ONE
    // separator character after the tag name and passes the rest verbatim.
    // `%% @doc   body` — one space consumed as separator, two remaining spaces
    // are part of the body and must be preserved.
    let src = "%% @doc   body with leading spaces\n";
    let sections = extract_docs(src);
    let body = &sections.sections[0].tags[0].body;
    assert_eq!(body, "  body with leading spaces");
}

#[test]
fn tag_with_no_body_has_empty_body() {
    let src = "%% @hidden\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Hidden);
    assert_eq!(tag.body, "");
}

#[test]
fn latin1_body_characters_preserved() {
    // U+00E9 is `e` with acute (latin-1 0xE9), valid UTF-8 2-byte sequence.
    let src = "%% @doc Caf\u{00E9} au lait\n";
    let sections = extract_docs(src);
    let body = &sections.sections[0].tags[0].body;
    assert!(body.contains('\u{00E9}'), "expected latin-1 char in body");
}

#[test]
fn latin1_initial_character_in_tag_name() {
    // U+00E9 (`é`, latin-1 0xE9) is a valid tag-name initial per
    // `is_tag_name_initial`: in the 0xC0-0xFF range, not 0xD7 or 0xF7.
    let src = "%% @\u{00E9}param arg the description\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(
        tag.name,
        TagName::Unknown("\u{00E9}param".to_owned()),
        "expected Unknown tag with latin-1 initial character"
    );
}

#[test]
fn leading_body_before_first_tag() {
    let src = "%% Some prose before the first tag.\n%% @doc the doc\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.leading_body, "Some prose before the first tag.");
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Doc);
}

#[test]
fn single_percent_lines_are_edoc_eligible() {
    // OTP's `remove_percent_chars/1` treats `%` the same as `%%` and `%%%`:
    // the leading `%` becomes a space, then `scan_lines` strips it. A single-`%`
    // line does NOT close an open block; it continues it.
    let src = "%% @doc block one\n% single percent\n%% @doc block two\n";
    let sections = extract_docs(src);
    // All three lines form one block with two @doc tags; the `% single percent`
    // line is a continuation appended to the first tag's body.
    assert_eq!(sections.sections.len(), 1, "{sections:?}");
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 2);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    // Continuation body preserves leading whitespace: the single `%` becomes
    // one space, then the original ` single percent` follows verbatim, giving
    // two leading spaces.
    assert_eq!(sec.tags[0].body, "block one\n  single percent");
    assert_eq!(sec.tags[1].name, TagName::Doc);
    assert_eq!(sec.tags[1].body, "block two");
}

#[test]
fn span_lines_tracked_correctly() {
    let src = "foo() -> ok.\n%% @doc spans\n%% two lines\nbar() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.start_line, 2);
    assert_eq!(sec.end_line, 3);
}

#[test]
fn tag_at_end_of_file_without_trailing_newline() {
    let src = "%% @doc no trailing newline";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    assert_eq!(sections.sections[0].tags[0].body, "no trailing newline");
}

#[test]
fn colon_separator_after_tag_name() {
    // OTP `scan_tag_2` accepts ':' as a separator after the tag name.
    let src = "%% @since:1.0\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Since);
    assert_eq!(tag.body, "1.0");
}

#[test]
fn bare_todo_at_line_start_recognised_as_todo() {
    // Per `edoc_tags:scan_lines/4` line 142 in OTP: a `%%` line whose content
    // starts with `TODO:` is equivalent to `@TODO`. The `:` is the separator;
    // OTP's `scan_tag_2` consumes exactly one separator char and passes the
    // rest verbatim, so the space after `:` is preserved in the body.
    let src = "%% TODO: clean this up\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Todo);
    assert_eq!(tag.body, " clean this up");
}

#[test]
fn bare_todo_mid_block_starts_new_tag() {
    // Per `edoc_tags:scan_tag_lines/7` line 210: encountering `TODO:` while
    // collecting a previous tag's body closes the previous tag and starts a
    // new TODO tag. The `:` is the separator; the space after it is preserved
    // in the body (OTP's `scan_tag_2` consumes exactly one separator char).
    let src = "%% @doc the doc body\n%% TODO: follow up\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 2);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[0].body, "the doc body");
    assert_eq!(sec.tags[1].name, TagName::Todo);
    assert_eq!(sec.tags[1].body, " follow up");
}

#[test]
fn single_percent_produces_tag() {
    // OTP's `remove_percent_chars/1` treats `%` identically to `%%`:
    // `% @doc single` -> ` @doc single` -> tag marker found after trim.
    let src = "% @doc single\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1, "{sections:?}");
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Doc);
    assert_eq!(tag.body, "single");
}

#[test]
fn at_sign_not_followed_by_valid_name_char_is_not_a_tag() {
    // `@` followed by a digit (not valid initial) should NOT produce a tag.
    let src = "%% @1nvalid tag name\n%% plain prose\n%% @doc real tag\n";
    let sections = extract_docs(src);
    // The block contains `@doc` so it has a section.
    assert_eq!(sections.sections.len(), 1);
    // `@1nvalid` is treated as body text (in leading_body or current tag body),
    // `@doc` starts the actual tag.
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Doc);
}

#[test]
fn underscore_at_marker_in_continuation_stays_body_text() {
    // Inside an open `@doc` tag, OTP's `scan_tag_lines` (edoc_tags.erl:201-211)
    // opens a new tag only on `@`+LETTER. There is NO `_` arm, so `@_foo` falls
    // to the catch-all and is appended as body text -- it must NOT create a
    // spurious `Unknown("_foo")` tag.
    let src = "%% @doc the doc body\n%% @_foo not a tag\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(
        sec.tags.len(),
        1,
        "@_foo in continuation must not open a tag: {sec:?}"
    );
    assert_eq!(sec.tags[0].name, TagName::Doc);
    // `%% @_foo not a tag` -> `"  " ++ " @_foo not a tag"` appended verbatim.
    assert_eq!(sec.tags[0].body, "the doc body\n   @_foo not a tag");
    assert!(
        !sec.tags
            .iter()
            .any(|t| t.name == TagName::Unknown("_foo".to_owned())),
        "no spurious Unknown(\"_foo\") tag may be produced"
    );
}

#[test]
fn underscore_at_marker_as_first_tag_is_a_tag() {
    // At block start (no tag open yet) OTP's `scan_tag` (edoc_tags.erl:158)
    // DOES accept `_` as a valid tag-name initial. `@_foo` as the first marker
    // of a block must still parse as a tag -- the continuation tightening must
    // not regress this.
    let src = "%% @_foo a private-ish tag\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Unknown("_foo".to_owned()));
    assert_eq!(sec.tags[0].body, "a private-ish tag");
}

#[test]
fn continuation_body_preserves_double_percent_leading_spaces() {
    // `%% continued` continuation -> `remove_percent_chars` turns `%%` into two
    // spaces, then the original ` continued` follows, giving three leading
    // spaces. OTP's `scan_tag_lines` catch-all appends this verbatim.
    let src = "%% @doc x\n%% continued\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Doc);
    assert_eq!(tag.body, "x\n   continued");
}

#[test]
fn empty_double_percent_line_in_body_contributes_two_spaces() {
    // An empty `%%` continuation line: `remove_percent_chars` converts `%%`
    // into two spaces and there is nothing after, so OTP appends "  " (two
    // spaces) as a body line.
    let src = "%% @doc first\n%%\n%% third\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Doc);
    assert_eq!(tag.body, "first\n  \n   third");
}

#[test]
fn continuation_preserves_more_percent_spaces_than_one_chunk() {
    let percents = "%".repeat(96);
    let src = format!("%% @doc first\n{percents}continued\n");
    let sections = extract_docs(&src);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.body, format!("first\n{}continued", " ".repeat(96)));
}

#[test]
fn empty_opening_body_retains_first_continuation_separator() {
    // OTP's `scan_tag_2` pushes the (empty) opening line as the tag's
    // first body line (edoc_tags.erl:184: `scan_tag_2([], ...) ->
    // scan_tag_lines(Ss, T, [[]], ...)`), and `append_lines`
    // (edoc_tags.erl:215-224) joins successive lines with a newline. A
    // tag opened with an empty body therefore starts its first
    // continuation with a newline, not glued onto the empty line.
    let src = "%% @doc\n%% first continuation\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Doc);
    // `\n` (after the retained empty opening line) + two percent spaces +
    // the original ` first continuation`.
    assert_eq!(tag.body, "\n   first continuation");
}

#[test]
fn invalid_continuation_marker_closes_tag_and_drops_line() {
    // OTP's `scan_tag_lines` closes the open tag as soon as the line
    // begins `@`+LETTER (edoc_tags.erl:201-208), BEFORE the marker is
    // validated; the invalid-separator catch-all (`scan_tag_2`, line 185)
    // then drops the line entirely. `@foo.bar` must therefore close
    // `@doc` and contribute NO body text, and the next line starts with
    // no tag open: block-start rules, where `@_foo` IS a valid tag.
    let src = "%% @doc the doc body\n%% @foo.bar dropped\n%% @_foo now a tag\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(
        sec.tags.len(),
        2,
        "expected closed @doc plus @_foo: {sec:?}"
    );
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(
        sec.tags[0].body, "the doc body",
        "the dropped line must not be appended as body text"
    );
    assert_eq!(sec.tags[1].name, TagName::Unknown("_foo".to_owned()));
    assert_eq!(sec.tags[1].body, "now a tag");

    // An untagged line after the block already produced a tag is not
    // leading prose: OTP's catch-all drops it, so `leading_body` (which
    // promises text before the first tag) stays empty.
    let src = "%% @doc first\n%% @bad.name\n%% orphan\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[0].body, "first");
    assert_eq!(
        sec.leading_body, "",
        "post-tag untagged lines must not become leading prose: {sec:?}"
    );
}

#[test]
fn non_otp_whitespace_before_marker_is_not_a_tag() {
    // OTP's marker scanners skip only space and tab before looking for
    // `@` (edoc_tags.erl:139-143,197-200); other Unicode whitespace (e.g.
    // NBSP U+00A0) leaves the line as ordinary text, not a tag marker.
    let src = "%%\u{00A0}@doc not a tag\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert!(
        sections.sections.is_empty(),
        "NBSP before the marker must not open a tag: {sections:?}"
    );

    // Pre-tag prose keeps its Unicode-stripped text: the NBSP is not a
    // marker boundary, but `leading_body` stores the fully
    // whitespace-stripped prose.
    let src = "%%\u{00A0}intro\n%% @doc first\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(
        sec.leading_body, "intro",
        "leading prose must store the whitespace-stripped text: {sec:?}"
    );
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[0].body, "first");
}

// ---------------------------------------------------------------------------
// probe() -- ADR 0018 format-detection entry point
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_false_for_empty_source() {
    assert!(!probe(""));
}

#[test]
fn probe_returns_false_when_no_edoc_tags() {
    assert!(!probe("%% plain comment\nfoo() -> ok.\n"));
}

#[test]
fn probe_returns_true_when_edoc_tag_present() {
    assert!(probe("%% @doc Does the thing.\nfoo() -> ok.\n"));
}

#[test]
fn probe_returns_true_when_only_unknown_tag_present() {
    // Unknown tags still produce a section with TagName::Unknown.
    assert!(probe("%% @made_up body\nfoo() -> ok.\n"));
}
