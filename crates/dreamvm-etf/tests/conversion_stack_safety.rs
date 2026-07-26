#![allow(missing_docs)]

use std::any::Any;
use std::cell::RefCell;
use std::sync::Arc;

use dreamvm_etf::{EtfError, dream_to_etf, dream_to_etf_for_format, etf_to_dream_with_atom};
use dreamvm_term::{
    AtomIndex, ErasedResource, FunClosure, FunKind, NativeRecord as DreamNativeRecord,
    Pid as DreamPid, ResourceRef, Term,
};
use erly_etf::{Export, NativeRecord, NewFun, Term as EtfTerm};
use erly_symbols::{Atom, Pid, Port, Ref};

const DEEP_NESTING: usize = 50_000;
const SMALL_STACK: usize = 128 * 1024;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn atom_index(name: &str) -> AtomIndex {
    AtomIndex::pack(atom(name), 0, 0)
}

fn creator() -> DreamPid {
    DreamPid::new(Pid::new(atom("nonode@nohost"), 7, 0, 0))
}

fn local_fun(env: Vec<Term>) -> Term {
    Term::fun(FunClosure {
        module: atom_index("conversion_test"),
        function: atom_index("nested"),
        arity: 0,
        fun_label: 0,
        env,
        index: 3,
        old_uniq: 4,
        new_uniq: Some(Box::new([0x5a; 16])),
        kind: FunKind::Local,
        creator: Some(creator()),
    })
}

fn native_record(value: Term) -> Term {
    Term::native_record(DreamNativeRecord {
        module: atom_index("conversion_test"),
        name: atom_index("wrapper"),
        is_exported: true,
        fields: vec![(atom_index("value"), value)],
    })
}

struct DummyResource;

impl ErasedResource for DummyResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn resource() -> Term {
    Term::resource(ResourceRef::from_erased(
        Arc::new(DummyResource),
        "conversion_test::DummyResource",
    ))
}

fn run_on_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(f)
        .expect("spawn conversion thread")
        .join()
        .expect("conversion must not overflow the native stack");
}

fn count_etf_nodes(root: &EtfTerm) -> usize {
    let mut pending = vec![root];
    let mut count = 0;
    while let Some(term) = pending.pop() {
        count += 1;
        match term {
            EtfTerm::Tuple(elements) => pending.extend(elements),
            EtfTerm::List { elements, tail } => {
                pending.extend(elements);
                pending.push(tail);
            }
            EtfTerm::Map(pairs) => {
                for (key, value) in pairs {
                    pending.push(key);
                    pending.push(value);
                }
            }
            EtfTerm::NewFun(fun) => pending.extend(&fun.free_vars),
            EtfTerm::NativeRecord(record) => {
                pending.extend(record.fields.iter().map(|(_, value)| value));
            }
            _ => {}
        }
    }
    count
}

fn assert_display_conversion(name: &str, build: impl FnOnce() -> Term + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let dream = build();
            let etf = dream_to_etf_for_format(&dream);
            assert!(
                !matches!(etf, EtfTerm::Port(_)),
                "a valid compound root must not collapse to the display placeholder"
            );
            assert!(
                count_etf_nodes(&etf) > DEEP_NESTING,
                "display conversion must retain the complete deep structure"
            );
            drop(etf);
            drop(dream);
        })
        .expect("spawn conversion thread")
        .join()
        .expect("display conversion and cleanup must fit on the small native stack");
}

#[test]
fn display_conversion_is_stack_safe_across_every_compound_position() {
    assert_display_conversion("display-conversion-deep-tuple", || {
        let mut value = Term::int(0);
        for _ in 0..DEEP_NESTING {
            value = Term::tuple1(value);
        }
        value
    });
    assert_display_conversion("display-conversion-deep-list-head", || {
        let mut value = Term::int(0);
        for _ in 0..DEEP_NESTING {
            value = Term::cons(value, Term::nil());
        }
        value
    });
    assert_display_conversion("display-conversion-deep-improper-tail", || {
        let mut value = Term::int(0);
        for _ in 0..DEEP_NESTING {
            value = Term::cons(Term::int(0), Term::tuple1(value));
        }
        value
    });
    assert_display_conversion("display-conversion-deep-map-value", || {
        let mut value = Term::int(0);
        for _ in 0..DEEP_NESTING {
            value = Term::map_from_pairs(vec![(Term::int(0), value)]);
        }
        value
    });
    assert_display_conversion("display-conversion-deep-fun-environment", || {
        let mut value = Term::int(0);
        for _ in 0..DEEP_NESTING {
            value = local_fun(vec![value]);
        }
        value
    });
    assert_display_conversion("display-conversion-deep-record-field", || {
        let mut value = Term::int(0);
        for _ in 0..DEEP_NESTING {
            value = native_record(value);
        }
        value
    });
}

#[test]
fn display_conversion_substitutes_nested_resource_and_invalid_leaves_locally() {
    let resource = resource();
    let expected_port_id = resource.as_resource().expect("resource term").as_ptr() as usize as u64;
    let hamt = Term::map_from_pairs(
        (0..33)
            .map(|key| {
                let value = if key == 17 {
                    resource.clone()
                } else {
                    Term::int(key + 100)
                };
                (Term::int(key), value)
            })
            .collect(),
    );
    let term = Term::tuple(vec![
        Term::cons(resource.clone(), Term::tuple1(resource.clone())),
        Term::map_from_pairs(vec![(Term::int(1), resource.clone())]),
        hamt,
        local_fun(vec![resource.clone()]),
        native_record(resource),
        Term::tuple1(Term::NON_VALUE),
    ]);

    let converted = dream_to_etf_for_format(&term);
    let EtfTerm::Tuple(elements) = &converted else {
        panic!("display conversion must retain the tuple root");
    };

    let assert_resource_port = |term: &EtfTerm| {
        let EtfTerm::Port(port) = term else {
            panic!("nested resource must become a synthetic port, got {term:?}");
        };
        assert_eq!(port.node().as_str(), "nonode@nohost");
        assert_eq!(port.id(), expected_port_id);
        assert_eq!(port.creation(), 0);
    };
    let assert_placeholder = |term: &EtfTerm| {
        let EtfTerm::Port(port) = term else {
            panic!("invalid leaf must become the display placeholder, got {term:?}");
        };
        assert_eq!(port.id(), 0);
    };

    let EtfTerm::List {
        elements: list_elements,
        tail,
    } = &elements[0]
    else {
        panic!("first element must remain a list");
    };
    assert_resource_port(&list_elements[0]);
    let EtfTerm::Tuple(improper_tail) = tail.as_ref() else {
        panic!("improper tail must remain a tuple");
    };
    assert_resource_port(&improper_tail[0]);

    let EtfTerm::Map(pairs) = &elements[1] else {
        panic!("second element must remain a map");
    };
    assert_resource_port(&pairs[0].1);

    let EtfTerm::Map(hamt_pairs) = &elements[2] else {
        panic!("third element must remain a HAMT-backed map");
    };
    assert_eq!(hamt_pairs.len(), 33);
    for (expected_key, (key, _value)) in hamt_pairs.iter().enumerate() {
        assert!(
            matches!(key, EtfTerm::SmallInteger(actual) if usize::from(*actual) == expected_key),
            "HAMT keys must retain deterministic sorted order"
        );
    }
    assert_resource_port(&hamt_pairs[17].1);

    let EtfTerm::NewFun(fun) = &elements[3] else {
        panic!("resource-bearing fun must retain its NEW_FUN_EXT shape");
    };
    assert_resource_port(&fun.free_vars[0]);

    let EtfTerm::NativeRecord(record) = &elements[4] else {
        panic!("resource-bearing record must retain its RECORD_EXT shape");
    };
    assert_resource_port(&record.fields[0].1);

    let EtfTerm::Tuple(invalid_wrapper) = &elements[5] else {
        panic!("invalid leaf wrapper must remain a tuple");
    };
    assert_placeholder(&invalid_wrapper[0]);

    assert!(matches!(
        dream_to_etf(&term),
        Err(EtfError::UnsupportedTermShape {
            reason: "Resource terms are not ETF-serialisable (OTP: not distributable)"
        })
    ));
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
