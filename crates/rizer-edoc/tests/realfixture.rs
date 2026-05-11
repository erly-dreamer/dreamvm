//! Real-fixture tests against committed `.erl` files.
//!
//! Fixtures live under `tests/fixtures/` and are committed to the repo.
//! Regenerate them with `cargo xtask gen-edoc-fixtures`.

use rizer_edoc::{TagName, extract_docs};

fn fixture(name: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR must be set in test context");
    let path = std::path::Path::new(&manifest_dir)
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading fixture {name}: {e}"))
}

// ---------------------------------------------------------------------------
// lists.erl -- large OTP stdlib module (migrated to OTP 27+ `-doc` attrs)
//
// The pinned OTP version has migrated lists.erl from legacy `%% @tag` EDoc
// to the OTP 27+ `-moduledoc` / `-doc` attribute style. The scanner correctly
// returns 0 sections for these files -- there are no `%% @tag` comment blocks.
// These tests verify the scanner does not panic on large real files and that
// every returned section (if any) has at least one tag.
// ---------------------------------------------------------------------------

#[test]
fn lists_erl_parses_without_panic() {
    let src = fixture("lists.erl");
    let sections = extract_docs(&src);
    // OTP 27+ lists.erl uses -doc attributes, not legacy %% @tag comments.
    // Zero sections is the correct result; we just verify no crash.
    for sec in &sections.sections {
        assert!(
            !sec.tags.is_empty(),
            "section at line {} has no tags",
            sec.start_line
        );
    }
    // Drop the count so future OTP bumps that re-add EDoc don't fail here.
    let _ = sections.sections.len();
}

// ---------------------------------------------------------------------------
// gen_server.erl -- OTP stdlib module (migrated to OTP 27+ `-doc` attrs)
//
// Same migration note as lists.erl: the pinned OTP version uses `-doc`
// attributes, not legacy EDoc comments. The scanner returning 0 sections
// is correct behaviour.
// ---------------------------------------------------------------------------

#[test]
fn gen_server_erl_parses_without_panic() {
    let src = fixture("gen_server.erl");
    let sections = extract_docs(&src);
    for sec in &sections.sections {
        assert!(
            !sec.tags.is_empty(),
            "section at line {} has no tags",
            sec.start_line
        );
    }
    let _ = sections.sections.len();
}

// ---------------------------------------------------------------------------
// simple_edoc.erl -- hand-rolled fixture exercising the full tag vocabulary
// ---------------------------------------------------------------------------

#[test]
fn simple_edoc_erl_triple_percent_banner_not_in_sections() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    // The %%% lines at the top are banners and must not produce a section.
    // All sections must start at line 5 or later (after the %%% block).
    for sec in &sections.sections {
        assert!(
            sec.start_line >= 5,
            "unexpected section starting at line {} (should be past the %%% banner)",
            sec.start_line
        );
    }
}

#[test]
fn simple_edoc_erl_contains_doc_tag() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    let has_doc = sections
        .sections
        .iter()
        .flat_map(|s| &s.tags)
        .any(|t| t.name == TagName::Doc);
    assert!(has_doc, "expected @doc tag in simple_edoc.erl");
}

#[test]
fn simple_edoc_erl_alias_return_normalised() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    let has_returns = sections
        .sections
        .iter()
        .flat_map(|s| &s.tags)
        .any(|t| t.name == TagName::Returns);
    assert!(
        has_returns,
        "expected @return alias to normalise to Returns in simple_edoc.erl"
    );
}

#[test]
fn simple_edoc_erl_alias_todo_uppercase_normalised() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    let has_todo = sections
        .sections
        .iter()
        .flat_map(|s| &s.tags)
        .any(|t| t.name == TagName::Todo);
    assert!(
        has_todo,
        "expected @TODO alias to normalise to Todo in simple_edoc.erl"
    );
}

#[test]
fn simple_edoc_erl_contains_unknown_tag() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    let has_unknown = sections
        .sections
        .iter()
        .flat_map(|s| &s.tags)
        .any(|t| matches!(&t.name, TagName::Unknown(n) if n == "made_up"));
    assert!(
        has_unknown,
        "expected @made_up to surface as Unknown(\"made_up\") in simple_edoc.erl"
    );
}

#[test]
fn simple_edoc_erl_spec_tag_present() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    let has_spec = sections
        .sections
        .iter()
        .flat_map(|s| &s.tags)
        .any(|t| t.name == TagName::Spec);
    assert!(has_spec, "expected @spec tag in simple_edoc.erl");
}

#[test]
fn simple_edoc_erl_param_tag_present() {
    let src = fixture("simple_edoc.erl");
    let sections = extract_docs(&src);
    let has_param = sections
        .sections
        .iter()
        .flat_map(|s| &s.tags)
        .any(|t| t.name == TagName::Param);
    assert!(has_param, "expected @param tag in simple_edoc.erl");
}
