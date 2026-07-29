use std::hash::{DefaultHasher, Hash, Hasher};

use erly_etf::{BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term};
use erly_symbols::{Atom, Pid, Port, Ref};

fn atom(name: &'static str) -> Atom {
    Atom::known(name)
}

fn pid() -> Pid {
    Pid::new(atom("deep@localhost"), 7, 11, 13)
}

fn wrap_deep(mut term: Term, depth: usize) -> Term {
    for level in 0..depth {
        term = match level % 5 {
            0 => Term::Tuple(vec![term]),
            1 => Term::List {
                elements: vec![Term::SmallInteger(1)],
                tail: Box::new(term),
            },
            2 => Term::Map(vec![(Term::Atom(atom("key")), term)]),
            3 => Term::native_record(NativeRecord {
                module: atom("deep_module"),
                name: atom("deep_record"),
                is_exported: true,
                fields: vec![(atom("value"), term)],
            }),
            _ => Term::new_fun(NewFun {
                size: 73,
                arity: 1,
                uniq: [level as u8; 16],
                index: level as u32,
                module: atom("deep_module"),
                old_index: 17,
                old_uniq: 19,
                pid: pid(),
                free_vars: vec![term],
            }),
        };
    }
    term
}

#[test]
fn deep_term_drop_is_safe_on_a_64_kib_stack() {
    std::thread::Builder::new()
        .name("deep-term-drop".into())
        .stack_size(64 * 1024)
        .spawn(|| drop(wrap_deep(Term::Nil, 50_000)))
        .expect("spawn deep-term drop test")
        .join()
        .expect("deep-term drop must not overflow the stack");
}

#[test]
fn deep_term_clone_equality_and_hash_are_safe_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .name("deep-term-value-traits".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_deep(Term::Nil, 20_000);
            let cloned = term.clone();
            assert!(term == cloned);
            let different = wrap_deep(Term::SmallInteger(0), 20_000);
            assert!(term != different);

            let mut left_hash = DefaultHasher::new();
            term.hash(&mut left_hash);
            let mut right_hash = DefaultHasher::new();
            cloned.hash(&mut right_hash);
            assert_eq!(left_hash.finish(), right_hash.finish());
        })
        .expect("spawn deep-term value-trait test")
        .join()
        .expect("deep-term value traits must not overflow the stack");
}

#[test]
#[cfg(target_pointer_width = "64")]
fn term_layout_remains_stable() {
    assert_eq!(std::mem::size_of::<Term>(), 56);
    assert_eq!(std::mem::align_of::<Term>(), 8);
}

#[test]
fn iterative_debug_preserves_compact_derived_output_for_every_variant() {
    let reference = Ref::new(atom("node@localhost"), 5, &[7, 11]).expect("valid reference");
    let cases = vec![
        (Term::SmallInteger(1), "SmallInteger(1)"),
        (Term::Integer(-2), "Integer(-2)"),
        (
            Term::BigInt(BigInt {
                sign: Sign::Negative,
                digits: vec![3, 4],
            }),
            "BigInt(BigInt { sign: Negative, digits: [3, 4] })",
        ),
        (
            Term::Float(EtfFloat::try_from(-0.0).expect("finite float")),
            "Float(EtfFloat(-0.0))",
        ),
        (
            Term::Atom(atom("sample")),
            "Atom(Atom { inner: \"sample\" })",
        ),
        (
            Term::Tuple(vec![Term::Integer(6), Term::Atom(atom("tuple"))]),
            "Tuple([Integer(6), Atom(Atom { inner: \"tuple\" })])",
        ),
        (Term::Nil, "Nil"),
        (
            Term::List {
                elements: vec![Term::Integer(8)],
                tail: Box::new(Term::Atom(atom("tail"))),
            },
            "List { elements: [Integer(8)], tail: Atom(Atom { inner: \"tail\" }) }",
        ),
        (Term::Binary(vec![9, 10]), "Binary([9, 10])"),
        (
            Term::BitBinary(BitBinary::new(vec![0b1010_0000], 4).expect("valid bit binary")),
            "BitBinary(BitBinary { bytes: [160], bits_in_last_byte: 4 })",
        ),
        (
            Term::Map(vec![
                (Term::Atom(atom("map_key")), Term::Integer(12)),
                (Term::Atom(atom("map_key_2")), Term::Integer(13)),
            ]),
            concat!(
                "Map([(Atom(Atom { inner: \"map_key\" }), Integer(12)), ",
                "(Atom(Atom { inner: \"map_key_2\" }), Integer(13))])"
            ),
        ),
        (
            Term::native_record(NativeRecord {
                module: atom("sample_module"),
                name: atom("sample_record"),
                is_exported: true,
                fields: vec![
                    (atom("field"), Term::Integer(14)),
                    (atom("field_2"), Term::Integer(15)),
                ],
            }),
            concat!(
                "NativeRecord(NativeRecord { module: Atom { inner: \"sample_module\" }, ",
                "name: Atom { inner: \"sample_record\" }, is_exported: true, fields: ",
                "[(Atom { inner: \"field\" }, Integer(14)), ",
                "(Atom { inner: \"field_2\" }, Integer(15))] })"
            ),
        ),
        (
            Term::Pid(pid()),
            concat!(
                "Pid(Pid { node: Atom { inner: \"deep@localhost\" }, id: 7, ",
                "serial: 11, creation: 13 })"
            ),
        ),
        (
            Term::Port(Port::new(atom("node@localhost"), 16, 17)),
            concat!(
                "Port(Port { node: Atom { inner: \"node@localhost\" }, id: 16, ",
                "creation: 17 })"
            ),
        ),
        (
            Term::Reference(reference),
            concat!(
                "Reference(Ref { node: Atom { inner: \"node@localhost\" }, ",
                "creation: 5, ids: [7, 11] })"
            ),
        ),
        (
            Term::Export(Export {
                module: atom("sample_module"),
                function: atom("sample_function"),
                arity: 2,
            }),
            concat!(
                "Export(Export { module: Atom { inner: \"sample_module\" }, ",
                "function: Atom { inner: \"sample_function\" }, arity: 2 })"
            ),
        ),
        (
            Term::new_fun(NewFun {
                size: 18,
                arity: 1,
                uniq: [19; 16],
                index: 20,
                module: atom("sample_module"),
                old_index: 21,
                old_uniq: 22,
                pid: pid(),
                free_vars: vec![Term::Integer(23), Term::Atom(atom("free_var_2"))],
            }),
            concat!(
                "NewFun(NewFun { size: 18, arity: 1, uniq: [19, 19, 19, 19, ",
                "19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19], index: 20, ",
                "module: Atom { inner: \"sample_module\" }, old_index: 21, ",
                "old_uniq: 22, pid: Pid { node: Atom { inner: \"deep@localhost\" }, ",
                "id: 7, serial: 11, creation: 13 }, free_vars: [Integer(23), ",
                "Atom(Atom { inner: \"free_var_2\" })] })"
            ),
        ),
    ];

    for (term, expected) in cases {
        assert_eq!(format!("{term:?}"), expected);
    }
}

#[test]
fn alternate_debug_is_deliberately_compact() {
    let term = wrap_deep(Term::Atom(atom("leaf")), 25);
    assert_eq!(format!("{term:#?}"), format!("{term:?}"));
}

#[test]
fn iterative_debug_closes_empty_compounds() {
    let empty_record = Term::native_record(NativeRecord {
        module: atom("m"),
        name: atom("r"),
        is_exported: false,
        fields: vec![],
    });
    let empty_fun = Term::new_fun(NewFun {
        size: 0,
        arity: 0,
        uniq: [0; 16],
        index: 0,
        module: atom("m"),
        old_index: 0,
        old_uniq: 0,
        pid: pid(),
        free_vars: vec![],
    });

    assert_eq!(format!("{:?}", Term::Tuple(vec![])), "Tuple([])");
    assert_eq!(format!("{:?}", Term::Map(vec![])), "Map([])");
    assert_eq!(
        format!("{empty_record:?}"),
        concat!(
            "NativeRecord(NativeRecord { module: Atom { inner: \"m\" }, ",
            "name: Atom { inner: \"r\" }, is_exported: false, fields: [] })"
        )
    );
    assert!(format!("{empty_fun:?}").ends_with("free_vars: [] })"));
}

#[test]
fn deep_mixed_debug_is_safe_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .name("deep-term-debug".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_deep(Term::Nil, 20_000);
            let rendered = format!("{term:?}");
            assert!(rendered.starts_with("NewFun(NewFun {"));
            assert!(rendered.contains("Nil"));
            assert!(!rendered.contains('\n'));
            drop(rendered);
            drop(term);
        })
        .expect("spawn deep-term debug test")
        .join()
        .expect("deep-term Debug must not overflow the stack");
}

#[test]
fn wide_tuple_debug_keeps_a_depth_bounded_frontier() {
    let width = 10_000;
    let term = Term::Tuple(
        std::iter::repeat_with(|| Term::SmallInteger(1))
            .take(width)
            .collect(),
    );
    let rendered = format!("{term:?}");
    assert_eq!(rendered.len(), 7 + 17 * width);
    assert!(rendered.starts_with("Tuple([SmallInteger(1), SmallInteger(1)"));
    assert!(rendered.ends_with("SmallInteger(1)])"));
}

struct FailAfter {
    remaining: usize,
}

impl std::fmt::Write for FailAfter {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        if text.len() > self.remaining {
            return Err(std::fmt::Error);
        }
        self.remaining -= text.len();
        Ok(())
    }
}

#[test]
fn formatter_failure_unwinds_deep_debug_without_recursive_cleanup() {
    std::thread::Builder::new()
        .name("deep-term-debug-error".into())
        .stack_size(128 * 1024)
        .spawn(|| {
            let term = wrap_deep(Term::Nil, 20_000);
            let mut sink = FailAfter { remaining: 256 };
            let result = std::fmt::write(&mut sink, format_args!("{term:?}"));
            assert_eq!(result, Err(std::fmt::Error));
            drop(term);
        })
        .expect("spawn failing deep-term debug test")
        .join()
        .expect("formatter failure cleanup must not overflow the stack");
}

#[derive(Hash)]
enum DerivedTerm {
    SmallInteger(u8),
    Integer(i32),
    BigInt(BigInt),
    Float(EtfFloat),
    Atom(Atom),
    Tuple(Vec<DerivedTerm>),
    Nil,
    List {
        elements: Vec<DerivedTerm>,
        tail: Box<DerivedTerm>,
    },
    Binary(Vec<u8>),
    BitBinary(BitBinary),
    Map(Vec<(DerivedTerm, DerivedTerm)>),
    NativeRecord {
        module: Atom,
        name: Atom,
        is_exported: bool,
        fields: Vec<(Atom, DerivedTerm)>,
    },
    Pid(Pid),
    Port(Port),
    Reference(Ref),
    Export(Export),
    NewFun {
        size: u32,
        arity: u8,
        uniq: [u8; 16],
        index: u32,
        module: Atom,
        old_index: i32,
        old_uniq: i32,
        pid: Pid,
        free_vars: Vec<DerivedTerm>,
    },
}

fn as_derived(term: &Term) -> DerivedTerm {
    match term {
        Term::SmallInteger(value) => DerivedTerm::SmallInteger(*value),
        Term::Integer(value) => DerivedTerm::Integer(*value),
        Term::BigInt(value) => DerivedTerm::BigInt(value.clone()),
        Term::Float(value) => DerivedTerm::Float(*value),
        Term::Atom(value) => DerivedTerm::Atom(value.clone()),
        Term::Tuple(elements) => DerivedTerm::Tuple(elements.iter().map(as_derived).collect()),
        Term::Nil => DerivedTerm::Nil,
        Term::List { elements, tail } => DerivedTerm::List {
            elements: elements.iter().map(as_derived).collect(),
            tail: Box::new(as_derived(tail)),
        },
        Term::Binary(value) => DerivedTerm::Binary(value.clone()),
        Term::BitBinary(value) => DerivedTerm::BitBinary(value.clone()),
        Term::Map(pairs) => DerivedTerm::Map(
            pairs
                .iter()
                .map(|(key, value)| (as_derived(key), as_derived(value)))
                .collect(),
        ),
        Term::NativeRecord(record) => DerivedTerm::NativeRecord {
            module: record.module.clone(),
            name: record.name.clone(),
            is_exported: record.is_exported,
            fields: record
                .fields
                .iter()
                .map(|(name, value)| (name.clone(), as_derived(value)))
                .collect(),
        },
        Term::Pid(value) => DerivedTerm::Pid(value.clone()),
        Term::Port(value) => DerivedTerm::Port(value.clone()),
        Term::Reference(value) => DerivedTerm::Reference(value.clone()),
        Term::Export(value) => DerivedTerm::Export(value.clone()),
        Term::NewFun(fun) => DerivedTerm::NewFun {
            size: fun.size,
            arity: fun.arity,
            uniq: fun.uniq,
            index: fun.index,
            module: fun.module.clone(),
            old_index: fun.old_index,
            old_uniq: fun.old_uniq,
            pid: fun.pid.clone(),
            free_vars: fun.free_vars.iter().map(as_derived).collect(),
        },
    }
}

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut state = DefaultHasher::new();
    value.hash(&mut state);
    state.finish()
}

#[test]
fn iterative_hash_matches_the_previous_derived_field_order() {
    let reference = Ref::new(atom("node@localhost"), 5, &[7, 11]).expect("valid reference");
    let samples = vec![
        Term::SmallInteger(1),
        Term::Integer(-2),
        Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![3, 4],
        }),
        Term::Float(EtfFloat::try_from(-0.0).expect("finite float")),
        Term::Atom(atom("sample")),
        Term::Tuple(vec![Term::Integer(6), Term::Atom(atom("tuple"))]),
        Term::Nil,
        Term::List {
            elements: vec![Term::Integer(8)],
            tail: Box::new(Term::Atom(atom("tail"))),
        },
        Term::Binary(vec![9, 10]),
        Term::BitBinary(BitBinary::new(vec![0b1010_0000], 4).expect("valid bit binary")),
        Term::Map(vec![
            (Term::Atom(atom("map_key")), Term::Integer(12)),
            (Term::Atom(atom("map_key_2")), Term::Integer(13)),
        ]),
        Term::native_record(NativeRecord {
            module: atom("sample_module"),
            name: atom("sample_record"),
            is_exported: true,
            fields: vec![
                (atom("field"), Term::Integer(14)),
                (atom("field_2"), Term::Integer(15)),
            ],
        }),
        Term::Pid(pid()),
        Term::Port(Port::new(atom("node@localhost"), 16, 17)),
        Term::Reference(reference),
        Term::Export(Export {
            module: atom("sample_module"),
            function: atom("sample_function"),
            arity: 2,
        }),
        Term::new_fun(NewFun {
            size: 18,
            arity: 1,
            uniq: [19; 16],
            index: 20,
            module: atom("sample_module"),
            old_index: 21,
            old_uniq: 22,
            pid: pid(),
            free_vars: vec![Term::Integer(23), Term::Atom(atom("free_var_2"))],
        }),
    ];

    for sample in &samples {
        assert_eq!(hash_of(sample), hash_of(&as_derived(sample)));
    }
}
