//! Tests for comment-block boundary detection.

use rizer_edoc::{TagName, extract_docs};

#[test]
fn blank_line_closes_block() {
    let src = "%% @doc first\n\n%% @doc second\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 2);
}

#[test]
fn code_line_closes_block() {
    let src = "%% @doc first\nfoo() -> ok.\n%% @doc second\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 2);
}

#[test]
fn triple_percent_continues_block() {
    // OTP's `remove_percent_chars/1` treats `%%%` the same as `%%`: each `%`
    // becomes a space, leading whitespace stripped, then scanned for tags. A
    // `%%%` line does NOT close an open block; it continues it.
    // `%%% banner` has no tag marker, so its content (`"banner"`) is appended
    // to the current tag's body as a continuation line.
    let src = "%% @doc first\n%%% banner\n%% @doc second\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 2);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[0].body, "first\nbanner");
    assert_eq!(sec.tags[1].name, TagName::Doc);
    assert_eq!(sec.tags[1].body, "second");
}

#[test]
fn consecutive_blocks_without_separator_merge() {
    // Two blocks joined directly (no intervening non-%% line) are one block.
    let src = "%% @doc first tag\n%% @since 1.0\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    assert_eq!(sections.sections[0].tags.len(), 2);
}

#[test]
fn block_with_no_tags_is_dropped() {
    let src = "%% No tags here.\n%% Just prose.\n";
    let sections = extract_docs(src);
    assert!(sections.sections.is_empty());
}

#[test]
fn multi_block_file_all_counted() {
    // Three separate blocks each with one tag.
    let src = concat!(
        "%% @doc one\n",
        "foo() -> ok.\n",
        "%% @doc two\n",
        "bar() -> ok.\n",
        "%% @doc three\n",
        "baz() -> ok.\n",
    );
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 3);
}

#[test]
fn start_line_and_end_line_accurate() {
    // Lines 3..5 are the comment block.
    let src = "foo() -> ok.\nbar() -> ok.\n%% @doc line3\n%% line4\n%% line5\nbaz() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.start_line, 3);
    assert_eq!(sec.end_line, 5);
}

#[test]
fn leading_body_accumulated_across_continuation_lines() {
    let src = "%% First prose line.\n%% Second prose line.\n%% @doc the tag\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.leading_body, "First prose line.\nSecond prose line.");
    assert_eq!(sec.tags.len(), 1);
    assert_eq!(sec.tags[0].name, TagName::Doc);
}

#[test]
fn tag_body_continues_past_next_continuation_lines() {
    let src = "%% @doc Line A.\n%% Line B.\n%% Line C.\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.body, "Line A.\nLine B.\nLine C.");
}

#[test]
fn second_tag_in_block_splits_correctly() {
    let src = "%% @doc First tag body.\n%% @since 2.0\nfoo() -> ok.\n";
    let sections = extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let sec = &sections.sections[0];
    assert_eq!(sec.tags.len(), 2);
    assert_eq!(sec.tags[0].name, TagName::Doc);
    assert_eq!(sec.tags[0].body, "First tag body.");
    assert_eq!(sec.tags[1].name, TagName::Since);
    assert_eq!(sec.tags[1].body, "2.0");
}
