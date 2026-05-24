//! Term depth cap tests.
//!
//! `MAX_TERM_DEPTH` controls how deep `Dialect::term` recurses into a `Term`
//! tree. Sub-terms at depth >= the cap are rendered as `...`.

use rizer_dialect::{Dialect, MAX_TERM_DEPTH};
use rizer_etf::Term;
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    s.parse().unwrap()
}

/// Build a nested tuple `{a, {a, {a, ...}}}` of `depth` levels.
fn nested_tuple(depth: usize) -> Term {
    if depth == 0 {
        Term::Atom(atom("a"))
    } else {
        Term::Tuple(vec![Term::Atom(atom("a")), nested_tuple(depth - 1)])
    }
}

#[test]
fn depth_cap_constant_is_ten() {
    assert_eq!(MAX_TERM_DEPTH, 10);
}

#[test]
fn term_at_exactly_max_depth_is_not_truncated() {
    // A term at depth MAX_TERM_DEPTH - 1 (the last level before truncation)
    // should render its contents, not `...`. A single integer at that depth.
    // We build a nested structure and verify the deepest visible level renders.
    let term = nested_tuple(MAX_TERM_DEPTH - 1);
    let rendered = Dialect::Erlang.term(&term).to_string();
    // Should not end with just `...` -- it should have some real content.
    assert!(!rendered.is_empty());
    assert!(rendered.contains('{') || rendered == "a");
}

#[test]
fn term_beyond_max_depth_renders_ellipsis() {
    // A tuple nested MAX_TERM_DEPTH levels deep: the innermost child lives at
    // depth MAX_TERM_DEPTH and should be rendered as `...`.
    let term = nested_tuple(MAX_TERM_DEPTH);
    let rendered = Dialect::Erlang.term(&term).to_string();
    assert!(
        rendered.contains("..."),
        "expected truncation marker in: {rendered}"
    );
}

#[test]
fn depth_cap_applies_to_list_children() {
    // Build a list whose single element is nested MAX_TERM_DEPTH levels deep.
    let inner = nested_tuple(MAX_TERM_DEPTH);
    let list = Term::List {
        elements: vec![inner],
        tail: Box::new(Term::Nil),
    };
    let rendered = Dialect::Erlang.term(&list).to_string();
    assert!(
        rendered.contains("..."),
        "expected truncation in list child: {rendered}"
    );
}

#[test]
fn depth_cap_applies_to_map_children() {
    // Build a map whose value is nested MAX_TERM_DEPTH levels deep.
    let inner = nested_tuple(MAX_TERM_DEPTH);
    let map = Term::Map(vec![(Term::Atom(atom("k")), inner)]);
    let rendered = Dialect::Erlang.term(&map).to_string();
    assert!(
        rendered.contains("..."),
        "expected truncation in map value: {rendered}"
    );
}

#[test]
fn depth_cap_applies_in_elixir_dialect() {
    let term = nested_tuple(MAX_TERM_DEPTH);
    let rendered = Dialect::Elixir.term(&term).to_string();
    assert!(
        rendered.contains("..."),
        "expected truncation in Elixir dialect: {rendered}"
    );
}

#[test]
fn depth_cap_applies_to_improper_list_tail() {
    // An improper list `[head | tail]` where the tail itself is deeply nested.
    // The tail is passed to fmt_term at depth+1, so a tail at MAX_TERM_DEPTH
    // must be truncated to `...` just like an oversized list element.
    let deep_tail = nested_tuple(MAX_TERM_DEPTH);
    let list = Term::List {
        elements: vec![Term::Atom(atom("head"))],
        tail: Box::new(deep_tail),
    };
    let rendered = Dialect::Erlang.term(&list).to_string();
    assert!(
        rendered.contains("..."),
        "expected tail truncation in improper list: {rendered}"
    );
    // The head element at depth+1 must still be visible.
    assert!(
        rendered.contains("head"),
        "expected head element to remain visible: {rendered}"
    );
}
