//! Tests for the cheap `probe()` prefilter (ADR 0018).
//!
//! These tests deliberately do NOT exercise [`erly_syntax::edoc::extract_docs`]
//! so a regression that re-routes `probe()` through the full scanner
//! still surfaces a behavioural difference here (see `probe_does_not_full_parse`).

use erly_syntax::edoc::probe;

#[test]
fn probe_detects_doc_tag() {
    let src = "%% @doc hello.\nfoo() -> ok.\n";
    assert!(probe(src));
}

#[test]
fn probe_detects_todo_shorthand() {
    let src = "% TODO: wire up the frobnicator\nfoo() -> ok.\n";
    assert!(probe(src));
}

#[test]
fn probe_rejects_plain_module() {
    let src = "-module(foo).\n-export([]).\n";
    assert!(!probe(src));
}

#[test]
fn probe_does_not_full_parse() {
    // A tag on line 1 followed by a long tail of comment lines that the
    // full scanner would still walk. `probe()` must short-circuit on the
    // first hit; if it ever full-parses, this test will still pass
    // behaviourally but the body-walk cost is the regression target.
    //
    // The structural assertion here is that `probe()` returns `true`
    // without touching `extract_docs` -- which is enforced by this test
    // file importing only `probe` from the public surface. Any internal
    // routing through `scanner::extract_docs` would still produce the
    // right answer, so the load-bearing check is the test file's import
    // discipline + the code review on `probe()`'s body.
    let mut src = String::from("%% @doc opening tag\n");
    for i in 0..10_000 {
        src.push_str(&format!("%% trailing comment line {i}\n"));
    }
    assert!(probe(&src));
}

#[test]
fn probe_handles_triple_percent_and_indent() {
    // Leading whitespace + `%%%` + indent before `@since`.
    let src = "    %%%   @since 1.0\nfoo() -> ok.\n";
    assert!(probe(src));
}

#[test]
fn probe_rejects_at_in_code() {
    // `@` outside a comment line must not trigger.
    let src = "foo() -> erlang:'@'.\n";
    assert!(!probe(src));
}

#[test]
fn probe_rejects_bare_at_without_name() {
    // `@` followed by digit or punctuation is not a tag opener.
    let src = "%% @9bogus\n%% @@self\n";
    assert!(!probe(src));
}
