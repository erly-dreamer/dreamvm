//! Tests for the cheap `probe()` prefilter (ADR 0018).
//!
//! These tests pin `probe()`'s behavioural contract only: they exercise
//! the public `probe` entry point and never call `extract_docs`.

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
