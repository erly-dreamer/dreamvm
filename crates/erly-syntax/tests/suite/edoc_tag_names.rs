//! Tests for `TagName::as_str` and alias normalisation.

use erly_syntax::edoc::TagName;

#[test]
fn as_str_known_variants() {
    assert_eq!(TagName::Author.as_str(), "author");
    assert_eq!(TagName::Copyright.as_str(), "copyright");
    assert_eq!(TagName::Deprecated.as_str(), "deprecated");
    assert_eq!(TagName::Doc.as_str(), "doc");
    assert_eq!(TagName::Docfile.as_str(), "docfile");
    assert_eq!(TagName::End.as_str(), "end");
    assert_eq!(TagName::Equiv.as_str(), "equiv");
    assert_eq!(TagName::Headerfile.as_str(), "headerfile");
    assert_eq!(TagName::Hidden.as_str(), "hidden");
    assert_eq!(TagName::Param.as_str(), "param");
    assert_eq!(TagName::Private.as_str(), "private");
    assert_eq!(TagName::Reference.as_str(), "reference");
    assert_eq!(TagName::Returns.as_str(), "returns");
    assert_eq!(TagName::See.as_str(), "see");
    assert_eq!(TagName::Since.as_str(), "since");
    assert_eq!(TagName::Spec.as_str(), "spec");
    assert_eq!(TagName::Throws.as_str(), "throws");
    assert_eq!(TagName::Title.as_str(), "title");
    assert_eq!(TagName::Todo.as_str(), "todo");
    assert_eq!(TagName::Type.as_str(), "type");
    assert_eq!(TagName::Version.as_str(), "version");
}

#[test]
fn as_str_unknown_preserves_verbatim() {
    assert_eq!(TagName::Unknown("made_up".to_owned()).as_str(), "made_up");
    assert_eq!(TagName::Unknown("ALLCAPS".to_owned()).as_str(), "ALLCAPS");
}

#[test]
fn alias_return_normalises_to_returns() {
    let src = "%% @return the result\n";
    let sections = erly_syntax::edoc::extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Returns);
}

#[test]
fn alias_todo_uppercase_normalises_to_todo() {
    let src = "%% @TODO fix this\n";
    let sections = erly_syntax::edoc::extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Todo);
}

#[test]
fn lowercase_todo_normalises_to_todo() {
    let src = "%% @todo also fix this\n";
    let sections = erly_syntax::edoc::extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Todo);
}

#[test]
fn unknown_tag_preserved_verbatim() {
    let src = "%% @made_up some content\n";
    let sections = erly_syntax::edoc::extract_docs(src);
    assert_eq!(sections.sections.len(), 1);
    let tag = &sections.sections[0].tags[0];
    assert_eq!(tag.name, TagName::Unknown("made_up".to_owned()));
    assert_eq!(tag.body, "some content");
}
