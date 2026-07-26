#![allow(missing_docs)]

use std::cell::RefCell;

use dreamvm_etf::{EtfError, dream_to_etf, etf_to_dream_with_atom};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Term};
use erly_etf::{Export, NativeRecord, NewFun, Term as EtfTerm};
use erly_symbols::{Atom, Pid, Port, Ref};

const DEEP_NESTING: usize = 50_000;
const SMALL_STACK: usize = 128 * 1024;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn run_on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(f)
        .expect("spawn conversion thread")
        .join()
        .expect("conversion must not overflow the native stack");
}

#[test]
fn dream_to_generic_conversion_is_stack_safe() {
    run_on_small_stack(|| {
        let mut dream = Term::int(7);
        for _ in 0..DEEP_NESTING {
            dream = Term::tuple1(dream);
        }

        let etf = dream_to_etf(&dream).expect("deep DREAM term converts");
        let mut cursor = &etf;
        for _ in 0..DEEP_NESTING {
            let EtfTerm::Tuple(elements) = cursor else {
                panic!("expected nested tuple, got {cursor:?}");
            };
            assert_eq!(elements.len(), 1);
            cursor = &elements[0];
        }
        assert!(matches!(cursor, EtfTerm::SmallInteger(7)));

        drop(etf);
        drop(dream);
    });
}

#[test]
fn generic_to_dream_conversion_is_stack_safe() {
    run_on_small_stack(|| {
        let mut etf = EtfTerm::SmallInteger(7);
        for _ in 0..DEEP_NESTING {
            etf = EtfTerm::Tuple(vec![etf]);
        }

        let dream = etf_to_dream_with_atom(&etf, &|name| Ok(AtomIndex::pack(name.clone(), 0, 0)))
            .expect("deep generic ETF term converts");
        let mut cursor = &dream;
        for _ in 0..DEEP_NESTING {
            let dreamvm_term::ReprView::Tuple(elements) = cursor.view() else {
                panic!("expected nested tuple, got {cursor:?}");
            };
            assert_eq!(elements.len(), 1);
            cursor = &elements[0];
        }
        assert!(matches!(cursor.view(), dreamvm_term::ReprView::Int(7)));

        drop(dream);
        drop(etf);
    });
}

#[test]
fn inbound_atom_callbacks_follow_wire_order_and_stop_after_failure() {
    let term = EtfTerm::Tuple(vec![
        EtfTerm::Atom(atom("tuple_atom")),
        EtfTerm::List {
            elements: vec![
                EtfTerm::Atom(atom("list_atom")),
                EtfTerm::Export(Export {
                    module: atom("export_module"),
                    function: atom("export_function"),
                    arity: 1,
                }),
            ],
            tail: Box::new(EtfTerm::Atom(atom("list_tail"))),
        },
        EtfTerm::Map(vec![(
            EtfTerm::Atom(atom("map_key")),
            EtfTerm::Pid(Pid::new(atom("pid_node"), 1, 2, 3)),
        )]),
        EtfTerm::NativeRecord(NativeRecord {
            module: atom("record_module"),
            name: atom("record_name"),
            is_exported: true,
            fields: vec![
                (atom("field_a"), EtfTerm::Atom(atom("value_a"))),
                (
                    atom("field_b"),
                    EtfTerm::Port(Port::new(atom("port_node"), 4, 5)),
                ),
            ],
        }),
        EtfTerm::NewFun(NewFun {
            size: 0,
            arity: 0,
            uniq: [7; 16],
            index: 8,
            module: atom("fun_module"),
            old_index: 9,
            old_uniq: 10,
            pid: Pid::new(atom("creator_node"), 11, 12, 13),
            free_vars: vec![EtfTerm::Atom(atom("free_atom"))],
        }),
        EtfTerm::Reference(Ref::new(atom("ref_node"), 14, &[15, 16, 17]).expect("valid reference")),
    ]);

    let expected = [
        "tuple_atom",
        "list_atom",
        "export_module",
        "export_function",
        "list_tail",
        "map_key",
        "pid_node",
        "record_module",
        "record_name",
        "field_a",
        "field_b",
        "value_a",
        "port_node",
        "fun_module",
        "creator_node",
        "free_atom",
        "ref_node",
    ];

    let observed = RefCell::new(Vec::new());
    etf_to_dream_with_atom(&term, &|name| {
        observed.borrow_mut().push(name.as_str().to_owned());
        Ok(AtomIndex::pack(name.clone(), 0, 0))
    })
    .expect("complete conversion");
    assert_eq!(observed.into_inner(), expected);

    let stopped = RefCell::new(Vec::new());
    let error = etf_to_dream_with_atom(&term, &|name| {
        stopped.borrow_mut().push(name.as_str().to_owned());
        if name.as_str() == "field_b" {
            Err(EtfError::AtomTableCapExceeded)
        } else {
            Ok(AtomIndex::pack(name.clone(), 0, 0))
        }
    })
    .expect_err("configured callback failure must stop conversion");
    assert!(matches!(error, EtfError::AtomTableCapExceeded));
    assert_eq!(stopped.into_inner(), expected[..11]);
}

#[test]
fn inbound_map_keeps_last_duplicate_and_leaf_bytes_are_owned() {
    let mut source = EtfTerm::Map(vec![
        (EtfTerm::Integer(2), EtfTerm::Integer(20)),
        (EtfTerm::Integer(1), EtfTerm::Integer(10)),
        (EtfTerm::Integer(2), EtfTerm::Integer(21)),
        (EtfTerm::Integer(3), EtfTerm::Binary(vec![1, 2, 3])),
    ]);
    let converted =
        etf_to_dream_with_atom(&source, &|name| Ok(AtomIndex::pack(name.clone(), 0, 0)))
            .expect("map conversion");
    let expected = Term::map_from_pairs(vec![
        (Term::int(1), Term::int(10)),
        (Term::int(2), Term::int(21)),
        (Term::int(3), Term::binary(vec![1, 2, 3])),
    ]);
    assert_eq!(converted, expected);

    let EtfTerm::Map(pairs) = &mut source else {
        unreachable!("source was constructed as a map");
    };
    let EtfTerm::Binary(bytes) = &mut pairs[3].1 else {
        unreachable!("last value was constructed as a binary");
    };
    bytes[0] = 99;
    drop(source);
    assert_eq!(converted, expected, "converted binary owns its bytes");

    let dream_binary = Term::binary(vec![4, 5, 6]);
    let generic = dream_to_etf(&dream_binary).expect("binary conversion");
    drop(dream_binary);
    assert!(matches!(generic, EtfTerm::Binary(ref bytes) if bytes == &[4, 5, 6]));
}

#[test]
fn local_fun_creator_identity_is_preserved_while_its_node_is_admitted() {
    let creator = Pid::new(atom("creator@host"), 3, 4, 5);
    let term = EtfTerm::NewFun(NewFun {
        size: 0,
        arity: 0,
        uniq: [1; 16],
        index: 2,
        module: atom("module"),
        old_index: 3,
        old_uniq: 4,
        pid: creator.clone(),
        free_vars: vec![],
    });
    let converted = etf_to_dream_with_atom(&term, &|name| Ok(AtomIndex::pack(name.clone(), 0, 0)))
        .expect("fun conversion");
    let dream_creator = match converted.view() {
        dreamvm_term::ReprView::Fun(fun) => fun.creator.as_ref().expect("creator"),
        other => panic!("expected fun, got {other:?}"),
    };
    assert_eq!(dream_creator, &DreamPid::new(creator));
}
