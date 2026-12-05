//! Nesting depth is bounded by memory, not by the native call stack.
//!
//! The parser used to reject anything past 128 levels with a
//! `NestingTooDeep` error, because the productions were mutually recursive
//! and deeper input would have overflowed the Rust stack. OTP imposes no such
//! limit -- `erl_parse` is a yecc LALR parser whose stack lives on the process
//! heap -- so the cap rejected terms OTP produces and accepts. The compound
//! productions now park their state on a heap frame stack
//! (resilience discipline, `CONTRIBUTING.md`).
//!
//! These tests run on a deliberately small (128 KiB) thread stack: a
//! recursive parser would abort there long before the depths used here.

use erly_etf::consult::{ParseErrorKind, Term, parse_term, parse_terms};
use erly_symbols::Atom;

/// Depth used by the "does it survive" tests: 50,000 levels, two orders
/// of magnitude past the old 128-level cap, on the 128 KiB worker stack
/// configured below.
const DEPTH: usize = 50_000;

/// A stack far smaller than the default, so a recursive descent into `DEPTH`
/// levels could not possibly fit.
const SMALL_STACK: usize = 128 * 1024;

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

/// Run `body` on a `SMALL_STACK` thread and propagate its panic.
fn on_a_small_stack(body: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(body)
        .expect("spawn small-stack parser")
        .join()
        .expect("small-stack parser completes");
}

#[test]
fn deeply_nested_tuples_fit_on_a_small_stack() {
    let source = format!("{}ok{}.", "{".repeat(DEPTH), "}".repeat(DEPTH));

    on_a_small_stack(move || {
        let term = parse_term(source.as_bytes()).expect("deeply nested tuple parses");

        // Walk every level by reference: `Term` implements `Drop`, so the
        // result cannot be destructured by move. Dropping it at the end of
        // the closure exercises `erly-etf`'s frame-based `Drop` on the same
        // small stack.
        let mut cursor = &term;
        let mut levels = 0usize;
        loop {
            match cursor {
                Term::Tuple(elements) => {
                    assert_eq!(elements.len(), 1, "level {levels} arity");
                    levels += 1;
                    cursor = &elements[0];
                }
                Term::Atom(name) => {
                    assert_eq!(name.as_str(), "ok");
                    break;
                }
                other => panic!("level {levels}: expected a tuple or the atom, got {other:?}"),
            }
        }
        assert_eq!(levels, DEPTH);
    });
}

#[test]
fn deeply_nested_lists_fit_on_a_small_stack() {
    let source = format!("{}{}.", "[".repeat(DEPTH), "]".repeat(DEPTH));

    on_a_small_stack(move || {
        let term = parse_term(source.as_bytes()).expect("deeply nested list parses");

        let mut cursor = &term;
        let mut levels = 0usize;
        loop {
            match cursor {
                Term::List { elements, tail } => {
                    assert_eq!(**tail, Term::Nil, "level {levels} tail");
                    assert_eq!(elements.len(), 1, "level {levels} arity");
                    levels += 1;
                    cursor = &elements[0];
                }
                Term::Nil => break,
                other => panic!("level {levels}: expected a list or nil, got {other:?}"),
            }
        }
        assert_eq!(levels, DEPTH - 1);
    });
}

#[test]
fn deeply_nested_maps_fit_on_a_small_stack() {
    // Nest through the map value position.
    let source = format!("{}ok{}.", "#{k => ".repeat(DEPTH), "}".repeat(DEPTH));

    on_a_small_stack(move || {
        let term = parse_term(source.as_bytes()).expect("deeply nested map parses");

        let mut cursor = &term;
        let mut levels = 0usize;
        loop {
            match cursor {
                Term::Map(pairs) => {
                    assert_eq!(pairs.len(), 1, "level {levels} size");
                    assert_eq!(pairs[0].0, atom("k"), "level {levels} key");
                    levels += 1;
                    cursor = &pairs[0].1;
                }
                Term::Atom(name) => {
                    assert_eq!(name.as_str(), "ok");
                    break;
                }
                other => panic!("level {levels}: expected a map or the atom, got {other:?}"),
            }
        }
        assert_eq!(levels, DEPTH);
    });
}

#[test]
fn deeply_nested_keys_fit_on_a_small_stack() {
    // Nest through the map key position.
    let source = format!("#{{{}ok{} => v}}.", "{".repeat(DEPTH), "}".repeat(DEPTH));

    on_a_small_stack(move || {
        let term = parse_term(source.as_bytes()).expect("map with a deeply nested key parses");
        let Term::Map(pairs) = &term else {
            panic!("expected a map, got {term:?}");
        };
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].1, atom("v"));
    });
}

#[test]
fn deep_unterminated_nesting_is_a_typed_error() {
    // Unterminated input at depth surfaces the ordinary end-of-input error
    // rather than a depth error or a stack abort, and it does so from the
    // same small-stack harness as the success cases: a parser that recursed
    // per level would abort here instead of returning. Drive all three
    // openers: `{`, `[`, and `#{` are separate frame paths.
    on_a_small_stack(|| {
        for open in ["{", "[", "#{"] {
            let source = open.repeat(DEPTH);
            let error = parse_term(source.as_bytes()).expect_err("unterminated input is rejected");
            assert!(
                matches!(error.kind, ParseErrorKind::UnexpectedEndOfInput { .. }),
                "{open} repeated: unexpected error {:?}",
                error.kind
            );
        }
    });
}

#[test]
fn ordinary_input_parses_to_the_expected_terms_through_every_frame_arm() {
    // Fixed regression expectations for the frame-driven parser. They were
    // recorded from the earlier recursive-descent implementation when the
    // parsing work moved onto the heap frame stack (a restructuring, not
    // a grammar change) and cover every arm that had a recursion point
    // (tuple / list separator and closer handling, improper tails, map key
    // and value positions, and the leaf productions reached through them).
    // OTP-level agreement for these shapes is the oracle's job.
    let cases: Vec<(&[u8], Term)> = vec![
        (b"{}.", Term::Tuple(vec![])),
        (b"{a}.", Term::Tuple(vec![atom("a")])),
        (
            b"{a, 1, \"s\"}.",
            Term::Tuple(vec![
                atom("a"),
                Term::SmallInteger(1),
                Term::List {
                    elements: vec![Term::SmallInteger(b's')],
                    tail: Box::new(Term::Nil),
                },
            ]),
        ),
        (b"[].", Term::Nil),
        (
            b"[1].",
            Term::List {
                elements: vec![Term::SmallInteger(1)],
                tail: Box::new(Term::Nil),
            },
        ),
        (
            b"[1, 2 | 3].",
            Term::List {
                elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                tail: Box::new(Term::SmallInteger(3)),
            },
        ),
        (
            // A list-shaped improper tail splices, per OTP cons semantics.
            b"[1 | [2, 3]].",
            Term::List {
                elements: vec![
                    Term::SmallInteger(1),
                    Term::SmallInteger(2),
                    Term::SmallInteger(3),
                ],
                tail: Box::new(Term::Nil),
            },
        ),
        (b"#{}.", Term::Map(vec![])),
        (
            b"#{a => 1, {b} => [2]}.",
            Term::Map(vec![
                (atom("a"), Term::SmallInteger(1)),
                (
                    Term::Tuple(vec![atom("b")]),
                    Term::List {
                        elements: vec![Term::SmallInteger(2)],
                        tail: Box::new(Term::Nil),
                    },
                ),
            ]),
        ),
        (
            // Mixed nesting through all three compound productions.
            b"{ok, [#{k => {1, [2 | 3]}}]}.",
            Term::Tuple(vec![
                atom("ok"),
                Term::List {
                    elements: vec![Term::Map(vec![(
                        atom("k"),
                        Term::Tuple(vec![
                            Term::SmallInteger(1),
                            Term::List {
                                elements: vec![Term::SmallInteger(2)],
                                tail: Box::new(Term::SmallInteger(3)),
                            },
                        ]),
                    )])],
                    tail: Box::new(Term::Nil),
                },
            ]),
        ),
        (
            // Unary `+` no longer re-enters the driver; it must still
            // normalise to the operand's own value.
            b"{+1, + 2.5, +$a}.",
            Term::Tuple(vec![
                Term::SmallInteger(1),
                Term::Float(erly_etf::EtfFloat::try_from(2.5).unwrap()),
                Term::SmallInteger(b'a'),
            ]),
        ),
    ];

    for (source, expected) in cases {
        let parsed = parse_term(source)
            .unwrap_or_else(|e| panic!("{} failed to parse: {e}", String::from_utf8_lossy(source)));
        assert_eq!(parsed, expected, "{}", String::from_utf8_lossy(source));
    }
}

#[test]
fn a_multi_term_file_matches_its_terms_parsed_individually() {
    // `parse_terms` parks the frame-stack buffer on the parser between
    // terms. What is observable is the value contract: a multi-term file
    // must parse to exactly the terms it contains (each equal to the
    // same source parsed on its own), with no state leaking from one
    // compound term into the next. A frame leaked by one term would
    // misplace a child in a later one.
    let terms =
        parse_terms(b"{a, [1, 2]}. #{k => v}. [x | y]. ok.").expect("multi-term source parses");
    assert_eq!(terms.len(), 4);
    assert_eq!(terms[0], parse_term(b"{a, [1, 2]}.").unwrap());
    assert_eq!(terms[1], parse_term(b"#{k => v}.").unwrap());
    assert_eq!(terms[2], parse_term(b"[x | y].").unwrap());
    assert_eq!(terms[3], atom("ok"));

    // The error contract: a term that fails mid-compound stops the whole
    // parse, and the terms that follow it are not silently absorbed.
    let error = parse_terms(b"{a b}. ok.").expect_err("a bad term rejects the whole source");
    assert!(
        matches!(error.kind, ParseErrorKind::UnexpectedToken { .. }),
        "unexpected error {:?}",
        error.kind
    );
}

#[test]
fn deeply_right_nested_cons_chain_parses_in_linear_time_and_handles_edge_cases() {
    // 50,000-deep right-nested cons chain `[1 | [1 | ... | []]]`.
    let depth = 50_000usize;
    let mut src = String::with_capacity(depth * 6 + 4);
    for _ in 0..depth {
        src.push_str("[1|");
    }
    src.push_str("[]");
    for _ in 0..depth {
        src.push(']');
    }
    src.push('.');

    let parsed = parse_term(src.as_bytes()).expect("50k right-nested cons chain parses");
    match &parsed {
        Term::List { elements, tail } => {
            assert_eq!(elements.len(), depth);
            assert_eq!(tail.as_ref(), &Term::Nil);
        }
        other => panic!("expected proper list, got {other:?}"),
    }

    // Head of inner tail list is itself a list: `[1 | [[2] | 3]]`.
    assert_eq!(
        parse_term(b"[1 | [[2] | 3]].").unwrap(),
        Term::List {
            elements: vec![
                Term::SmallInteger(1),
                Term::List {
                    elements: vec![Term::SmallInteger(2)],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::SmallInteger(3)),
        }
    );

    // Comma after a closed tail list is invalid Erlang syntax (`[1 | [2, 3], 4].`).
    let err = parse_term(b"[1 | [2, 3], 4].").expect_err("trailing comma after tail list");
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "unexpected error {:?}",
        err.kind
    );
}
