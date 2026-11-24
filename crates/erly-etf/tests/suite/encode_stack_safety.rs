use erly_etf::{NativeRecord, NewFun, Term, encode_term, encode_with_prefix};
use erly_symbols::{Atom, Pid};

fn atom(name: &'static str) -> Atom {
    Atom::known(name)
}

fn pid() -> Pid {
    Pid::new(atom("node@host"), 7, 11, 13)
}

fn raw(term: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    encode_term(term, &mut out);
    out
}

fn new_fun(free_vars: Vec<Term>) -> Term {
    Term::new_fun(NewFun {
        size: 0,
        arity: 1,
        uniq: [0; 16],
        index: 2,
        module: atom("m"),
        old_index: 3,
        old_uniq: 4,
        pid: pid(),
        free_vars,
    })
}

fn wrap_mixed(mut term: Term, depth: usize) -> Term {
    for level in 0..depth {
        term = match level % 5 {
            0 => Term::Tuple(vec![term]),
            1 => Term::List {
                elements: vec![Term::Atom(atom("head"))],
                tail: Box::new(term),
            },
            2 => Term::Map(vec![(Term::Atom(atom("key")), term)]),
            3 => Term::native_record(NativeRecord {
                module: atom("deep_module"),
                name: atom("deep_record"),
                is_exported: true,
                fields: vec![(atom("value"), term)],
            }),
            _ => new_fun(vec![term]),
        };
    }
    term
}

#[test]
fn shallow_compound_bytes_preserve_wire_order_and_list_selection() {
    assert_eq!(raw(&Term::Tuple(vec![])), vec![104, 0]);
    assert_eq!(
        raw(&Term::Tuple(vec![Term::SmallInteger(1), Term::Integer(2),])),
        vec![104, 2, 97, 1, 98, 0, 0, 0, 2]
    );

    let empty_proper = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(raw(&empty_proper), vec![106]);

    let byte_string = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(raw(&byte_string), vec![107, 0, 2, 1, 2]);

    let empty_improper = Term::List {
        elements: vec![],
        tail: Box::new(Term::SmallInteger(9)),
    };
    assert_eq!(raw(&empty_improper), vec![108, 0, 0, 0, 0, 97, 9]);

    let non_string_list = Term::List {
        elements: vec![Term::Atom(atom("first")), Term::SmallInteger(2)],
        tail: Box::new(Term::Atom(atom("tail"))),
    };
    assert_eq!(
        raw(&non_string_list),
        vec![
            108, 0, 0, 0, 2, 119, 5, b'f', b'i', b'r', b's', b't', 97, 2, 119, 4, b't', b'a', b'i',
            b'l',
        ]
    );

    let map = Term::Map(vec![
        (Term::Atom(atom("k1")), Term::SmallInteger(1)),
        (Term::Atom(atom("k2")), Term::SmallInteger(2)),
    ]);
    assert_eq!(
        raw(&map),
        vec![
            116, 0, 0, 0, 2, 119, 2, b'k', b'1', 97, 1, 119, 2, b'k', b'2', 97, 2,
        ]
    );

    let record = Term::native_record(NativeRecord {
        module: atom("m"),
        name: atom("r"),
        is_exported: true,
        fields: vec![
            (atom("x"), Term::SmallInteger(1)),
            (atom("y"), Term::SmallInteger(2)),
        ],
    });
    assert_eq!(
        raw(&record),
        vec![
            67, 0, 0, 0, 2, 1, 119, 1, b'm', 119, 1, b'r', 119, 1, b'x', 119, 1, b'y', 97, 1, 97,
            2,
        ]
    );
}

#[test]
fn nested_new_fun_sizes_patch_after_each_environment() {
    let inner = new_fun(vec![Term::SmallInteger(5)]);
    let outer = new_fun(vec![inner]);
    let prefix = [0xAA, 0xBB, 0xCC];
    let mut out = prefix.to_vec();
    encode_term(&outer, &mut out);

    assert_eq!(&out[..prefix.len()], &prefix);
    let outer_tag = prefix.len();
    assert_eq!(out[outer_tag], 112);
    let outer_size = u32::from_be_bytes(
        out[outer_tag + 1..outer_tag + 5]
            .try_into()
            .expect("outer size field"),
    ) as usize;
    assert_eq!(outer_size, out.len() - outer_tag - 1);

    let inner_tag = out[outer_tag + 1..]
        .iter()
        .rposition(|byte| *byte == 112)
        .map(|offset| outer_tag + 1 + offset)
        .expect("nested NEW_FUN_EXT tag");
    let inner_size = u32::from_be_bytes(
        out[inner_tag + 1..inner_tag + 5]
            .try_into()
            .expect("inner size field"),
    ) as usize;
    assert_eq!(inner_size, out.len() - inner_tag - 1);
    assert!(inner_size < outer_size);
}

#[test]
fn fifty_thousand_unary_tuples_encode_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .name("deep-etf-tuple-encode".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let depth = 50_000;
            let mut term = Term::Nil;
            for _ in 0..depth {
                term = Term::Tuple(vec![term]);
            }

            let encoded = encode_with_prefix(&term);
            assert_eq!(encoded.len(), 1 + depth * 2 + 1);
            assert_eq!(encoded[0], 131);
            assert!(
                encoded[1..1 + depth * 2]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .all(|header| *header == [104, 1])
            );
            assert_eq!(encoded.last(), Some(&106));
            drop(encoded);
            drop(term);
        })
        .expect("spawn deep tuple encoder")
        .join()
        .expect("deep tuple encoding must not overflow the stack");
}

#[test]
fn twenty_thousand_mixed_frames_encode_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .name("deep-etf-mixed-encode".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_mixed(Term::Nil, 20_000);
            let encoded = encode_with_prefix(&term);
            assert_eq!(encoded[0], 131);
            assert_eq!(encoded[1], 112, "outermost wrapper is NewFun");
            assert!(encoded.len() > 20_000);
            drop(encoded);
            drop(term);
        })
        .expect("spawn mixed encoder")
        .join()
        .expect("mixed encoding must not overflow the stack");
}
