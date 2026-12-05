use erly_etf::io_lib::{IoLibError, format, write, write_limited};
use erly_etf::{NativeRecord, Term};
use erly_symbols::Atom;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn wrap_mixed(mut term: Term, depth: usize) -> Term {
    for level in 0..depth {
        term = match level % 6 {
            0 => Term::Tuple(vec![term]),
            1 => Term::List {
                elements: vec![Term::SmallInteger(0), term],
                tail: Box::new(Term::Nil),
            },
            2 => Term::List {
                elements: vec![Term::SmallInteger(1)],
                tail: Box::new(term),
            },
            3 => Term::Map(vec![(Term::Atom(atom("key")), term)]),
            4 => Term::Map(vec![(term, Term::Atom(atom("value")))]),
            _ => Term::native_record(NativeRecord {
                module: atom("deep"),
                name: atom("box"),
                is_exported: false,
                fields: vec![(atom("value"), term)],
            }),
        };
    }
    term
}

fn wrap_tuples(mut term: Term, depth: usize) -> Term {
    for _ in 0..depth {
        term = Term::Tuple(vec![term]);
    }
    term
}

#[test]
fn unlimited_compound_continuations_preserve_exact_order() {
    let term = Term::native_record(NativeRecord {
        module: atom("mod"),
        name: atom("rec"),
        is_exported: false,
        fields: vec![
            (
                atom("first"),
                Term::Map(vec![
                    (
                        Term::Tuple(vec![Term::Atom(atom("k1"))]),
                        Term::List {
                            elements: vec![
                                Term::SmallInteger(1),
                                Term::Tuple(vec![Term::Atom(atom("nested"))]),
                            ],
                            tail: Box::new(Term::Nil),
                        },
                    ),
                    (
                        Term::Atom(atom("k2")),
                        Term::List {
                            elements: vec![Term::SmallInteger(2)],
                            tail: Box::new(Term::Tuple(vec![Term::Atom(atom("tail"))])),
                        },
                    ),
                ]),
            ),
            (atom("last"), Term::Atom(atom("done"))),
        ],
    });

    assert_eq!(
        write(&term),
        "#mod:rec{first = #{{k1} => [1,{nested}],k2 => [2|{tail}]},last = done}"
    );
}

#[test]
fn unlimited_write_print_and_negative_explicit_depth_fit_on_a_small_stack() {
    // wrap_mixed builds single-entry maps, so the `~k` comparisons here
    // exercise sorted traversal of the map frame paths on a small stack;
    // multi-key key ordering has its own oracle coverage.
    std::thread::Builder::new()
        .name("deep-io-lib-unlimited".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_mixed(Term::Atom(atom("leaf")), 20_004);

            let written = write(&term);
            assert!(written.starts_with("#deep:box{value = "));
            assert!(written.contains("leaf"));
            assert!(written.contains("[1|"));
            assert!(written.contains(" => value}"));
            assert!(written.len() > 20_000);

            assert_eq!(format("~w", std::slice::from_ref(&term)).unwrap(), written);
            assert_eq!(format("~p", std::slice::from_ref(&term)).unwrap(), written);
            assert_eq!(format("~kw", std::slice::from_ref(&term)).unwrap(), written);
            assert_eq!(
                format("~W", &[term.clone(), Term::Integer(-1)]).unwrap(),
                written
            );
            assert_eq!(format("~P", &[term, Term::Integer(-1)]).unwrap(), written);
        })
        .expect("spawn unlimited io-lib formatter")
        .join()
        .expect("unlimited io-lib formatting must not overflow the stack");
}

#[test]
fn explicit_depth_and_invalid_depth_precedence_remain_bounded() {
    std::thread::Builder::new()
        .name("deep-io-lib-bounded".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_tuples(Term::Atom(atom("leaf")), 20_000);

            assert_eq!(write_limited(&term, 0), "...");
            assert_eq!(write_limited(&term, 3), "{{{...}}}");
            assert_eq!(
                format("~W", &[term.clone(), Term::Integer(3)]).unwrap(),
                "{{{...}}}"
            );
            assert_eq!(
                format("~P", &[term.clone(), Term::Integer(3)]).unwrap(),
                "{{{...}}}"
            );
            assert!(matches!(
                format("~W", &[term.clone(), Term::Atom(atom("bad_depth"))]),
                Err(IoLibError::WrongArgumentType {
                    control: 'W',
                    expected: "an integer",
                    ..
                })
            ));
            assert!(matches!(
                format("~z", &[term]),
                Err(IoLibError::UnknownControl { control: 'z', .. })
            ));
        })
        .expect("spawn bounded io-lib formatter")
        .join()
        .expect("bounded and invalid formatting cleanup must fit on the small stack");
}

#[test]
fn million_element_flat_tuple_matches_length_and_edges() {
    // Size stress for the wide-tuple continuation path: the assertions
    // cover the exact rendered length and the leading and trailing
    // element runs, not every middle element.
    let element_count = 1_000_000usize;
    let term = Term::Tuple(vec![Term::SmallInteger(7); element_count]);

    let rendered = write(&term);
    assert_eq!(rendered.len(), element_count * 2 + 1);
    assert!(rendered.starts_with("{7,7,7,7"));
    assert!(rendered.ends_with("7,7,7,7}"));
}

#[test]
fn deep_finite_depth_uses_heap_continuations() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_mixed(Term::Atom(atom("leaf")), 8004);
            assert_eq!(write_limited(&term, 20_000), write(&term));
            assert_eq!(
                format("~P", &[term.clone(), Term::Integer(20_000)]).unwrap(),
                write(&term)
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
