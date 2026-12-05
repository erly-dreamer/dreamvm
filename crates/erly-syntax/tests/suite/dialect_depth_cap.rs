//! Term nesting depth: unbounded by default, bounded on request.
//!
//! `Dialect::term` renders a term in full at any depth (OTP's `~p` has no
//! cap either). `Dialect::term_limited` takes the bound from the caller, the
//! way OTP's `~P` / `~W` do, and renders sub-terms past it as `...`.
//!
//! This crate used to hardcode a ten-level cap into `Dialect::term` and
//! truncate silently, with no way for a caller to ask for more.

use erly_etf::{NativeRecord, Term};
use erly_symbols::Atom;
use erly_syntax::dialect::Dialect;

/// Build a nested tuple `{a, {a, {a, ...}}}` of `depth` levels.
///
/// Built iteratively: the point of these tests is depth that a recursive
/// walk could not survive, so the fixture must not recurse either.
fn nested_tuple(depth: usize) -> Term {
    let mut term = Term::Atom(Atom::known("a"));
    for _ in 0..depth {
        term = Term::Tuple(vec![Term::Atom(Atom::known("a")), term]);
    }
    term
}

// ---------------------------------------------------------------------------
// Unlimited: the default
// ---------------------------------------------------------------------------

#[test]
fn the_default_render_does_not_truncate() {
    // Past the old ten-level cap: the whole nested structure renders, not
    // merely a structure with no ellipsis in it.
    const DEPTH: usize = 64;
    let term = nested_tuple(DEPTH);
    let rendered = Dialect::Erlang.term(&term).to_string();
    assert_eq!(rendered, nested_tuple_text(DEPTH));
}

#[test]
fn a_deeply_nested_term_renders_on_a_small_stack() {
    // 50 000 levels on a 128 KiB stack: a recursive renderer could not
    // reach anywhere near this depth. Building, rendering, and dropping the
    // term all stay off the native stack.
    const DEPTH: usize = 50_000;

    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            let term = nested_tuple(DEPTH);
            let rendered = Dialect::Erlang.term(&term).to_string();
            assert_eq!(rendered, nested_tuple_text(DEPTH));
        })
        .expect("spawn small-stack renderer")
        .join()
        .expect("small-stack renderer completes");
}

#[test]
fn every_compound_shape_renders_unlimited() {
    // Lists, maps, and native records each get their own frame variant, so
    // each needs its own run past the old cap.
    let list = Term::List {
        elements: vec![nested_tuple(32)],
        tail: Box::new(Term::Nil),
    };
    assert!(!Dialect::Erlang.term(&list).to_string().contains("..."));

    let map = Term::Map(vec![(Term::Atom(Atom::known("k")), nested_tuple(32))]);
    assert!(!Dialect::Erlang.term(&map).to_string().contains("..."));

    let record = Term::native_record(NativeRecord {
        module: Atom::known("user_mod"),
        name: Atom::known("point"),
        is_exported: true,
        fields: vec![(Atom::known("x"), nested_tuple(32))],
    });
    assert!(!Dialect::Erlang.term(&record).to_string().contains("..."));
}

// ---------------------------------------------------------------------------
// The rendering itself is unchanged
// ---------------------------------------------------------------------------

#[test]
fn ordinary_terms_render_exactly_as_before() {
    // The frame conversion is a restructuring, not a rendering change:
    // these are the strings the recursive renderer produced, covering every
    // separator and closer each compound shape emits.
    let cases: Vec<(Term, &str)> = vec![
        (Term::Nil, "[]"),
        (Term::Tuple(vec![]), "{}"),
        (Term::Map(vec![]), "#{}"),
        (
            Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(1)]),
            "{ok, 1}",
        ),
        (
            Term::List {
                elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            },
            "[1, 2]",
        ),
        (
            Term::List {
                elements: vec![Term::SmallInteger(1)],
                tail: Box::new(Term::SmallInteger(2)),
            },
            "[1|2]",
        ),
        (
            Term::Map(vec![
                (Term::Atom(Atom::known("a")), Term::SmallInteger(1)),
                (Term::Atom(Atom::known("b")), Term::SmallInteger(2)),
            ]),
            "#{a => 1, b => 2}",
        ),
        (
            Term::native_record(NativeRecord {
                module: Atom::known("user_mod"),
                name: Atom::known("point"),
                is_exported: true,
                fields: vec![
                    (Atom::known("x"), Term::SmallInteger(1)),
                    (Atom::known("y"), Term::SmallInteger(2)),
                ],
            }),
            "records:create(user_mod, point, [{x, 1}, {y, 2}], #{is_exported => true})",
        ),
        (
            // One literal nesting every compound shape (tuple, list, map)
            // plus an improper tail.
            Term::Tuple(vec![
                Term::Atom(Atom::known("ok")),
                Term::List {
                    elements: vec![Term::Map(vec![(
                        Term::Atom(Atom::known("k")),
                        Term::Tuple(vec![Term::SmallInteger(1)]),
                    )])],
                    tail: Box::new(Term::Atom(Atom::known("rest"))),
                },
            ]),
            "{ok, [#{k => {1}}|rest]}",
        ),
    ];

    for (term, expected) in cases {
        assert_eq!(Dialect::Erlang.term(&term).to_string(), expected);
    }

    // The Elixir map brace is the one dialect-dependent piece of compound
    // rendering.
    let map = Term::Map(vec![(Term::Atom(Atom::known("a")), Term::SmallInteger(1))]);
    assert_eq!(Dialect::Elixir.term(&map).to_string(), "%{:a => 1}");
}

// ---------------------------------------------------------------------------
// Caller-supplied bound
// ---------------------------------------------------------------------------

#[test]
fn a_limit_of_zero_truncates_the_whole_term() {
    let term = nested_tuple(3);
    assert_eq!(Dialect::Erlang.term_limited(&term, 0).to_string(), "...");
}

#[test]
fn the_limit_cuts_at_exactly_the_requested_level() {
    // `{a, {a, {a, a}}}`: the outermost tuple is at depth 0, its children at
    // depth 1, and so on.
    let term = nested_tuple(3);
    assert_eq!(
        Dialect::Erlang.term_limited(&term, 1).to_string(),
        "{..., ...}"
    );
    assert_eq!(
        Dialect::Erlang.term_limited(&term, 2).to_string(),
        "{a, {..., ...}}"
    );
    assert_eq!(
        Dialect::Erlang.term_limited(&term, 3).to_string(),
        "{a, {a, {..., ...}}}"
    );
    // A limit past the term's own depth renders it whole.
    assert_eq!(
        Dialect::Erlang.term_limited(&term, 99).to_string(),
        Dialect::Erlang.term(&term).to_string()
    );
}

#[test]
fn the_limit_applies_to_every_child_position() {
    let deep = nested_tuple(4);

    // List elements and the improper tail.
    let list = Term::List {
        elements: vec![Term::Atom(Atom::known("head"))],
        tail: Box::new(deep.clone()),
    };
    assert_eq!(
        Dialect::Erlang.term_limited(&list, 1).to_string(),
        "[...|...]"
    );
    // One level further: the shallow head renders, the deep tail truncates
    // one level in.
    assert_eq!(
        Dialect::Erlang.term_limited(&list, 2).to_string(),
        "[head|{..., ...}]"
    );

    // Map keys and values.
    let map = Term::Map(vec![(deep.clone(), deep.clone())]);
    assert_eq!(
        Dialect::Erlang.term_limited(&map, 1).to_string(),
        "#{... => ...}"
    );

    // Native record field values; the wrapper text stays visible.
    let record = Term::native_record(NativeRecord {
        module: Atom::known("user_mod"),
        name: Atom::known("point"),
        is_exported: true,
        fields: vec![(Atom::known("x"), deep)],
    });
    assert_eq!(
        Dialect::Erlang.term_limited(&record, 1).to_string(),
        "records:create(user_mod, point, [{x, ...}], #{is_exported => true})"
    );
}

#[test]
fn a_limit_applies_in_every_dialect() {
    let term = nested_tuple(4);
    for dialect in [Dialect::Erlang, Dialect::Elixir, Dialect::Gleam] {
        let rendered = dialect.term_limited(&term, 2).to_string();
        assert!(
            rendered.contains("..."),
            "{dialect:?} should truncate: {rendered}"
        );
    }
}

#[test]
fn a_very_large_limit_is_still_stack_safe() {
    // `usize::MAX` is a bound no term reaches, so the bounded path has to be
    // as stack-safe as the unlimited one. The rendered structure is checked
    // fully, so incomplete output cannot satisfy this test by merely
    // lacking the ellipsis.
    const DEPTH: usize = 50_000;

    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            let term = nested_tuple(DEPTH);
            let rendered = Dialect::Erlang.term_limited(&term, usize::MAX).to_string();
            // Compare the whole rendering: dropping a leaf would preserve
            // matching brace counts, so only exact equality establishes
            // completeness.
            assert_eq!(rendered, nested_tuple_text(DEPTH));
        })
        .expect("spawn small-stack renderer")
        .join()
        .expect("small-stack renderer completes");
}

/// The exact rendering of [`nested_tuple`]: `{a, {a, ... {a, a} ...}}`.
fn nested_tuple_text(depth: usize) -> String {
    let mut text = "{a, a}".to_string();
    for _ in 1..depth {
        text = format!("{{a, {text}}}");
    }
    text
}
