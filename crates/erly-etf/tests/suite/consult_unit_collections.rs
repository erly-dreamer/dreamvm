//! Unit tests for tuples, lists (proper/improper/nested), and maps.

use erly_etf::consult::{Term, parse_term, print_term};
use erly_symbols::Atom;

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn int(v: u8) -> Term {
    Term::SmallInteger(v)
}

// ---------------------------------------------------------------------------
// Tuples
// ---------------------------------------------------------------------------

#[test]
fn tuple_empty() {
    assert_eq!(parse_term(b"{}."), Ok(Term::Tuple(vec![])));
}

#[test]
fn tuple_one_element() {
    assert_eq!(parse_term(b"{ok}."), Ok(Term::Tuple(vec![atom("ok")])));
}

#[test]
fn tuple_two_elements() {
    assert_eq!(
        parse_term(b"{ok, 42}."),
        Ok(Term::Tuple(vec![atom("ok"), int(42)]))
    );
}

#[test]
fn tuple_four_elements() {
    assert_eq!(
        parse_term(b"{a, b, c, d}."),
        Ok(Term::Tuple(vec![
            atom("a"),
            atom("b"),
            atom("c"),
            atom("d")
        ]))
    );
}

#[test]
fn tuple_nested() {
    let inner1 = Term::Tuple(vec![int(1), int(2)]);
    let inner2 = Term::Tuple(vec![int(3), int(4)]);
    assert_eq!(
        parse_term(b"{{1, 2}, {3, 4}}."),
        Ok(Term::Tuple(vec![inner1, inner2]))
    );
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

#[test]
fn list_empty() {
    assert_eq!(parse_term(b"[]."), Ok(Term::Nil));
}

#[test]
fn list_single_element() {
    assert_eq!(
        parse_term(b"[1]."),
        Ok(Term::List {
            elements: vec![int(1)],
            tail: Box::new(Term::Nil),
        })
    );
}

#[test]
fn list_three_elements() {
    assert_eq!(
        parse_term(b"[1, 2, 3]."),
        Ok(Term::List {
            elements: vec![int(1), int(2), int(3)],
            tail: Box::new(Term::Nil),
        })
    );
}

#[test]
fn list_improper() {
    assert_eq!(
        parse_term(b"[1 | 2]."),
        Ok(Term::List {
            elements: vec![int(1)],
            tail: Box::new(int(2)),
        })
    );
}

#[test]
fn list_two_elements_improper() {
    assert_eq!(
        parse_term(b"[a, b | c]."),
        Ok(Term::List {
            elements: vec![atom("a"), atom("b")],
            tail: Box::new(atom("c")),
        })
    );
}

#[test]
fn list_improper_tail_is_list_flattens() {
    // OTP cons semantics: `[1, 2 | [3, 4]]` is `[1 | [2 | [3, 4]]]`, which
    // flattens to the proper list `[1, 2, 3, 4]` (erl_parse, not an improper
    // tail). Verified against OTP: parse_term yields `[1,2,3,4]`.
    assert_eq!(
        parse_term(b"[1, 2 | [3, 4]]."),
        Ok(Term::List {
            elements: vec![int(1), int(2), int(3), int(4)],
            tail: Box::new(Term::Nil),
        })
    );
}

#[test]
fn list_improper_tail_is_improper_list_preserved() {
    // The flattening adopts the inner tail: `[1 | [2 | 3]]` -> `[1, 2 | 3]`,
    // still improper because the innermost tail (3) is not a list.
    assert_eq!(
        parse_term(b"[1 | [2 | 3]]."),
        Ok(Term::List {
            elements: vec![int(1), int(2)],
            tail: Box::new(int(3)),
        })
    );
}

#[test]
fn list_nested() {
    // [1, [2, [3]]] parses as [1, [2, [3]]] where [3] is a proper list.
    let innermost = Term::List {
        elements: vec![int(3)],
        tail: Box::new(Term::Nil),
    };
    let middle = Term::List {
        elements: vec![int(2), innermost],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(
        parse_term(b"[1, [2, [3]]]."),
        Ok(Term::List {
            elements: vec![int(1), middle],
            tail: Box::new(Term::Nil),
        })
    );
}

#[test]
fn list_proper_with_nil_tail() {
    // [a, b | []] is the same as [a, b]
    let t = parse_term(b"[a, b | []].").unwrap();
    assert_eq!(
        t,
        Term::List {
            elements: vec![atom("a"), atom("b")],
            tail: Box::new(Term::Nil),
        }
    );
}

// ---------------------------------------------------------------------------
// Maps
// ---------------------------------------------------------------------------

#[test]
fn map_empty() {
    assert_eq!(parse_term(b"#{}."), Ok(Term::Map(vec![])));
}

#[test]
fn map_single_entry() {
    assert_eq!(
        parse_term(b"#{foo => 1}."),
        Ok(Term::Map(vec![(atom("foo"), int(1))]))
    );
}

#[test]
fn map_two_entries() {
    assert_eq!(
        parse_term(b"#{1 => 2, 3 => 4}."),
        Ok(Term::Map(vec![(int(1), int(2)), (int(3), int(4))]))
    );
}

#[test]
fn map_atom_keys() {
    assert_eq!(
        parse_term(b"#{a => b, c => d}."),
        Ok(Term::Map(vec![
            (atom("a"), atom("b")),
            (atom("c"), atom("d"))
        ]))
    );
}

#[test]
fn map_nested_value() {
    assert_eq!(
        parse_term(b"#{ok => {1, 2}}."),
        Ok(Term::Map(vec![(
            atom("ok"),
            Term::Tuple(vec![int(1), int(2)])
        )]))
    );
}

#[test]
fn map_duplicate_exact_keys_keep_the_last_value() {
    let source = b"#{a => first, a => last, #{b => 1, c => 2} => first, \
                    #{c => 2, b => 1} => last, 1 => integer, 1.0 => float}.";
    let term = parse_term(source).unwrap();
    let expected =
        parse_term(b"#{a => last, #{b => 1, c => 2} => last, 1 => integer, 1.0 => float}.")
            .unwrap();
    assert_eq!(
        erly_etf::compare_terms_exact(&term, &expected),
        std::cmp::Ordering::Equal
    );
}

// ---------------------------------------------------------------------------
// Mixed nested
// ---------------------------------------------------------------------------

#[test]
fn mixed_tuple_list_binary() {
    // Pin the complete combined term: list, map, and binary children in
    // source order, not just the outer tuple shape.
    assert_eq!(
        parse_term(b"{[1, 2], #{a => b}, <<\"binary\">>}."),
        Ok(Term::Tuple(vec![
            Term::List {
                elements: vec![int(1), int(2)],
                tail: Box::new(Term::Nil),
            },
            Term::Map(vec![(atom("a"), atom("b"))]),
            Term::Binary(b"binary".to_vec()),
        ]))
    );
}

#[test]
fn list_of_tuples() {
    assert_eq!(
        parse_term(b"[{ok, 1}, {error, 2}]."),
        Ok(Term::List {
            elements: vec![
                Term::Tuple(vec![atom("ok"), int(1)]),
                Term::Tuple(vec![atom("error"), int(2)]),
            ],
            tail: Box::new(Term::Nil),
        })
    );
}

#[test]
fn deeply_nested_compounds_print_on_a_small_stack() {
    fn nested_tuple(mut term: Term, depth: usize) -> Term {
        for _ in 0..depth {
            term = Term::Tuple(vec![term]);
        }
        term
    }

    fn nested_list(mut term: Term, depth: usize) -> Term {
        for _ in 0..depth {
            term = Term::List {
                elements: vec![term],
                tail: Box::new(Term::Nil),
            };
        }
        term
    }

    fn nested_map(mut term: Term, depth: usize) -> Term {
        for _ in 0..depth {
            term = Term::Map(vec![(atom("key"), term)]);
        }
        term
    }

    let tuple = nested_tuple(atom("ok"), 20_000);
    let list = nested_list(atom("ok"), 10_000);
    let map = nested_map(atom("ok"), 5_000);

    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            assert_eq!(
                print_term(&tuple),
                format!("{}ok{}", "{".repeat(20_000), "}".repeat(20_000))
            );
            assert_eq!(
                print_term(&list),
                format!("{}ok{}", "[".repeat(10_000), "]".repeat(10_000))
            );
            assert_eq!(
                print_term(&map),
                format!("{}ok{}", "#{key=>".repeat(5_000), "}".repeat(5_000))
            );
        })
        .expect("spawn small-stack source printer")
        .join()
        .expect("small-stack source printer completes");
}

#[test]
fn native_record_fields_keep_their_source_shape() {
    let record = Term::native_record(erly_etf::NativeRecord {
        module: "m".parse().unwrap(),
        name: "r".parse().unwrap(),
        is_exported: false,
        fields: vec![
            ("x".parse().unwrap(), int(1)),
            ("y".parse().unwrap(), Term::Tuple(vec![atom("ok")])),
        ],
    });

    assert_eq!(
        print_term(&record),
        "records:create(m, r, [{x, 1}, {y, {ok}}], #{is_exported => false})"
    );
}

// ---------------------------------------------------------------------------
// External funs
//
// OTP 29.1.2 `file:consult/1` reads `fun M:F/A` with literal atoms and an
// arity in 0..=255 as the external fun (`erl_parse:normalise/1`), and
// refuses every other `fun` form.
// ---------------------------------------------------------------------------

fn export(module: &str, function: &str, arity: u8) -> Term {
    Term::Export(erly_etf::Export {
        module: Atom::from_utf8(module.as_bytes()).unwrap(),
        function: Atom::from_utf8(function.as_bytes()).unwrap(),
        arity,
    })
}

#[test]
fn external_fun_is_an_export() {
    assert_eq!(
        parse_term(b"{custom, fun erlang:length/1}."),
        Ok(Term::Tuple(vec![
            atom("custom"),
            export("erlang", "length", 1)
        ]))
    );
    assert_eq!(
        parse_term(b"fun 'my mod':'f-x'/0."),
        Ok(export("my mod", "f-x", 0))
    );
    assert_eq!(parse_term(b"fun m : f / 255."), Ok(export("m", "f", 255)));
}

#[test]
fn external_fun_round_trips_through_the_printer() {
    let term = export("my mod", "f-x", 2);
    assert_eq!(
        parse_term(format!("{}.", print_term(&term)).as_bytes()),
        Ok(term)
    );
}

#[test]
fn other_fun_forms_are_not_terms() {
    for source in [
        &b"fun m:f/256."[..],
        b"fun f/2.",
        b"fun M:f/2.",
        b"fun m:f/-1.",
        b"fun m:f/$a.",
        b"fun m:f/+2.",
        b"fun m:f.",
        b"fun.",
    ] {
        assert!(
            parse_term(source).is_err(),
            "{:?} parsed",
            String::from_utf8_lossy(source)
        );
    }
}
