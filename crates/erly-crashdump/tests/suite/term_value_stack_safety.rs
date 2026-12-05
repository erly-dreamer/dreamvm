//! Stack-safety tests for `TermValue`'s Clone, PartialEq, Debug and
//! Drop, mirroring erly-etf's `term_stack_safety.rs`: deep values are
//! built in a loop (no builder recursion) and exercised on threads with
//! deliberately small stacks.

use erly_crashdump::TermValue;

const DEPTH: usize = 100_000;
const WIDTH: usize = 1_000_000;

fn deep_cons(leaf: TermValue, depth: usize) -> TermValue {
    let mut term = leaf;
    for _ in 0..depth {
        term = TermValue::Cons(Box::new(TermValue::SmallInt(1)), Box::new(term));
    }
    term
}

fn deep_tuple(leaf: TermValue, depth: usize) -> TermValue {
    let mut term = leaf;
    for _ in 0..depth {
        term = TermValue::Tuple(vec![term]);
    }
    term
}

fn deep_map(leaf: TermValue, depth: usize) -> TermValue {
    let mut term = leaf;
    for _ in 0..depth {
        term = TermValue::Map(vec![(TermValue::Atom("k".to_string()), term)]);
    }
    term
}

fn deep_mixed(leaf: TermValue, depth: usize) -> TermValue {
    let mut term = leaf;
    for level in 0..depth {
        term = match level % 3 {
            0 => TermValue::Cons(Box::new(TermValue::SmallInt(1)), Box::new(term)),
            1 => TermValue::Tuple(vec![term]),
            _ => TermValue::Map(vec![(TermValue::Atom("k".to_string()), term)]),
        };
    }
    term
}

fn golden_sample() -> TermValue {
    TermValue::Tuple(vec![
        TermValue::Atom("ok".to_string()),
        TermValue::SmallInt(-42),
        TermValue::BigInt("16#FF".to_string()),
        TermValue::Float("1.5e-3".to_string()),
        TermValue::Nil,
        TermValue::Cons(
            Box::new(TermValue::SmallInt(1)),
            Box::new(TermValue::Cons(
                Box::new(TermValue::SmallInt(2)),
                Box::new(TermValue::Nil),
            )),
        ),
        TermValue::Tuple(vec![]),
        TermValue::Map(vec![]),
        TermValue::Map(vec![
            (TermValue::Atom("key".to_string()), TermValue::SmallInt(7)),
            (
                TermValue::HeapPointer(0x7fad),
                TermValue::Tuple(vec![TermValue::Nil]),
            ),
        ]),
        TermValue::Pid {
            node: 1,
            id: 2,
            serial: 3,
        },
        TermValue::Port { node: 4, id: 5 },
        TermValue::Binary(vec![0, 1, 255]),
        TermValue::ExternalFormat(vec![131, 100]),
        TermValue::HeapPointer(48879),
        TermValue::InfoString("cannot encode".to_string()),
    ])
}

/// Debug output for shallow terms is byte-identical to the derived
/// output this crate shipped before the iterative impls; rizer and erly
/// tests print it. Golden taken from the derived formatter.
#[test]
fn shallow_debug_matches_derived_output() {
    let sample = golden_sample();
    let expected = concat!(
        r#"Tuple([Atom("ok"), SmallInt(-42), BigInt("16#FF"), Float("1.5e-3"), Nil, "#,
        "Cons(SmallInt(1), Cons(SmallInt(2), Nil)), Tuple([]), Map([]), ",
        r#"Map([(Atom("key"), SmallInt(7)), (HeapPointer(32685), Tuple([Nil]))]), "#,
        "Pid { node: 1, id: 2, serial: 3 }, Port { node: 4, id: 5 }, ",
        "Binary([0, 1, 255]), ExternalFormat([131, 100]), HeapPointer(48879), ",
        r#"InfoString("cannot encode")])"#,
    );
    assert_eq!(format!("{sample:?}"), expected);
}

#[test]
fn structural_equality_keeps_derived_semantics() {
    // Cons order: head before tail.
    assert_ne!(
        TermValue::Cons(
            Box::new(TermValue::SmallInt(1)),
            Box::new(TermValue::SmallInt(2))
        ),
        TermValue::Cons(
            Box::new(TermValue::SmallInt(2)),
            Box::new(TermValue::SmallInt(1))
        )
    );
    // Tuple element order.
    assert_ne!(
        TermValue::Tuple(vec![
            TermValue::Atom("a".to_string()),
            TermValue::SmallInt(1)
        ]),
        TermValue::Tuple(vec![
            TermValue::SmallInt(1),
            TermValue::Atom("a".to_string())
        ])
    );
    // Map pairs compare key first, then value.
    let map = |key: &str, value: i64| {
        TermValue::Map(vec![(
            TermValue::Atom(key.to_string()),
            TermValue::SmallInt(value),
        )])
    };
    assert_eq!(map("k", 1), map("k", 1));
    assert_ne!(map("k", 1), map("j", 1));
    assert_ne!(map("k", 1), map("k", 2));
    // Empty vs non-empty compounds.
    assert_ne!(
        TermValue::Tuple(vec![]),
        TermValue::Tuple(vec![TermValue::Nil])
    );
    assert_ne!(
        TermValue::Map(vec![]),
        TermValue::Map(vec![(TermValue::Nil, TermValue::Nil)])
    );
    // Mismatched variants are never equal, even with similar payloads.
    assert_ne!(
        TermValue::Atom("x".to_string()),
        TermValue::InfoString("x".to_string())
    );
    assert_ne!(TermValue::Nil, TermValue::Tuple(vec![]));
    // Pid and Port compare every field.
    let pid = |node: u32, id: u32, serial: u32| TermValue::Pid { node, id, serial };
    assert_eq!(pid(1, 2, 3), pid(1, 2, 3));
    assert_ne!(pid(1, 2, 3), pid(2, 2, 3));
    assert_ne!(pid(1, 2, 3), pid(1, 3, 3));
    assert_ne!(pid(1, 2, 3), pid(1, 2, 4));
    let port = |node: u64, id: u64| TermValue::Port { node, id };
    assert_eq!(port(4, 5), port(4, 5));
    assert_ne!(port(4, 5), port(5, 4));
    // Leaf payloads compare by content.
    assert_ne!(
        TermValue::Atom("a".to_string()),
        TermValue::Atom("b".to_string())
    );
    assert_ne!(TermValue::SmallInt(1), TermValue::SmallInt(2));
    assert_ne!(
        TermValue::BigInt("1".to_string()),
        TermValue::BigInt("2".to_string())
    );
    assert_ne!(
        TermValue::Float("1.0".to_string()),
        TermValue::Float("2.0".to_string())
    );
    assert_ne!(TermValue::Binary(vec![1]), TermValue::Binary(vec![2]));
    assert_ne!(
        TermValue::ExternalFormat(vec![1]),
        TermValue::ExternalFormat(vec![2])
    );
    assert_ne!(TermValue::HeapPointer(1), TermValue::HeapPointer(2));
}

fn drop_on_64_kib(name: &str, term: TermValue) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(64 * 1024)
        .spawn(move || drop(term))
        .expect("spawn deep-term-value drop test")
        .join()
        .expect("deep-term-value drop must not overflow the stack");
}

#[test]
fn deep_cons_drop_is_safe_on_a_64_kib_stack() {
    drop_on_64_kib("deep-cons-drop", deep_cons(TermValue::Nil, DEPTH));
}

#[test]
fn deep_tuple_drop_is_safe_on_a_64_kib_stack() {
    drop_on_64_kib("deep-tuple-drop", deep_tuple(TermValue::Nil, DEPTH));
}

#[test]
fn deep_map_drop_is_safe_on_a_64_kib_stack() {
    drop_on_64_kib("deep-map-drop", deep_map(TermValue::Nil, DEPTH));
}

#[test]
fn deep_mixed_drop_is_safe_on_a_64_kib_stack() {
    drop_on_64_kib("deep-mixed-drop", deep_mixed(TermValue::Nil, DEPTH));
}

fn clone_on_128_kib(name: &str, term: TermValue) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let cloned = term.clone();
            // The clone keeps the chain's outermost shape; content equality
            // against the original is asserted by the equality tests below.
            assert!(matches!(
                cloned,
                TermValue::Cons(..) | TermValue::Tuple(_) | TermValue::Map(_)
            ));
            drop(term);
            drop(cloned);
        })
        .expect("spawn deep-term-value clone test")
        .join()
        .expect("deep-term-value clone must not overflow the stack");
}

#[test]
fn deep_cons_clone_is_safe_on_a_128_kib_stack() {
    clone_on_128_kib("deep-cons-clone", deep_cons(TermValue::Nil, DEPTH));
}

#[test]
fn deep_tuple_clone_is_safe_on_a_128_kib_stack() {
    clone_on_128_kib("deep-tuple-clone", deep_tuple(TermValue::Nil, DEPTH));
}

#[test]
fn deep_map_clone_is_safe_on_a_128_kib_stack() {
    clone_on_128_kib("deep-map-clone", deep_map(TermValue::Nil, DEPTH));
}

#[test]
fn deep_mixed_clone_is_safe_on_a_128_kib_stack() {
    clone_on_128_kib("deep-mixed-clone", deep_mixed(TermValue::Nil, DEPTH));
}

fn equality_on_128_kib(name: &str, term: TermValue, different: TermValue) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let cloned = term.clone();
            assert!(term == cloned);
            assert!(term != different);
        })
        .expect("spawn deep-term-value equality test")
        .join()
        .expect("deep-term-value equality must not overflow the stack");
}

#[test]
fn deep_cons_equality_is_safe_on_a_128_kib_stack() {
    equality_on_128_kib(
        "deep-cons-eq",
        deep_cons(TermValue::Nil, DEPTH),
        deep_cons(TermValue::SmallInt(0), DEPTH),
    );
}

#[test]
fn deep_tuple_equality_is_safe_on_a_128_kib_stack() {
    equality_on_128_kib(
        "deep-tuple-eq",
        deep_tuple(TermValue::Nil, DEPTH),
        deep_tuple(TermValue::SmallInt(0), DEPTH),
    );
}

#[test]
fn deep_map_equality_is_safe_on_a_128_kib_stack() {
    equality_on_128_kib(
        "deep-map-eq",
        deep_map(TermValue::Nil, DEPTH),
        deep_map(TermValue::SmallInt(0), DEPTH),
    );
}

#[test]
fn deep_mixed_equality_is_safe_on_a_128_kib_stack() {
    equality_on_128_kib(
        "deep-mixed-eq",
        deep_mixed(TermValue::Nil, DEPTH),
        deep_mixed(TermValue::SmallInt(0), DEPTH),
    );
}

/// Expected renderings at depth 3, written out by hand from the format
/// rules; a wrong closer count or separator at any level fails here.
#[test]
fn deep_debug_renders_hand_written_strings_at_depth_3() {
    assert_eq!(
        format!("{:?}", deep_cons(TermValue::Nil, 3)),
        "Cons(SmallInt(1), Cons(SmallInt(1), Cons(SmallInt(1), Nil)))"
    );
    assert_eq!(
        format!("{:?}", deep_tuple(TermValue::Nil, 3)),
        "Tuple([Tuple([Tuple([Nil])])])"
    );
    assert_eq!(
        format!("{:?}", deep_map(TermValue::Nil, 3)),
        "Map([(Atom(\"k\"), Map([(Atom(\"k\"), Map([(Atom(\"k\"), Nil)]))]))])"
    );
}

fn debug_on_128_kib(name: &str, term: TermValue, prefix: &'static str, tail: String) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let rendered = format!("{term:?}");
            assert!(rendered.starts_with(prefix));
            assert!(rendered.ends_with(&tail));
            assert!(!rendered.contains('\n'));
            drop(rendered);
            drop(term);
        })
        .expect("spawn deep-term-value debug test")
        .join()
        .expect("deep-term-value Debug must not overflow the stack");
}

#[test]
fn deep_cons_debug_is_safe_on_a_128_kib_stack() {
    debug_on_128_kib(
        "deep-cons-debug",
        deep_cons(TermValue::Nil, DEPTH),
        "Cons(SmallInt(1), Cons(SmallInt(1), ",
        format!("Nil{}", ")".repeat(DEPTH)),
    );
}

#[test]
fn deep_tuple_debug_is_safe_on_a_128_kib_stack() {
    debug_on_128_kib(
        "deep-tuple-debug",
        deep_tuple(TermValue::Nil, DEPTH),
        "Tuple([Tuple([",
        format!("Nil{}", "])".repeat(DEPTH)),
    );
}

#[test]
fn deep_map_debug_is_safe_on_a_128_kib_stack() {
    debug_on_128_kib(
        "deep-map-debug",
        deep_map(TermValue::Nil, DEPTH),
        "Map([(Atom(\"k\"), Map([(Atom(\"k\"), ",
        format!("Nil{}", ")])".repeat(DEPTH)),
    );
}

#[test]
fn deep_mixed_debug_is_safe_on_a_128_kib_stack() {
    debug_on_128_kib(
        "deep-mixed-debug",
        deep_mixed(TermValue::Nil, DEPTH),
        "Cons(SmallInt(1), ",
        // Outermost closers of the mixed chain, inner to outer: tuple
        // "])", map pair-list-map ")])", cons ")".
        "]))]))".to_string(),
    );
}

#[test]
fn alternate_debug_is_deliberately_compact() {
    let sample = golden_sample();
    assert_eq!(format!("{sample:#?}"), format!("{sample:?}"));
    let term = deep_mixed(TermValue::Atom("leaf".to_string()), 25);
    assert_eq!(format!("{term:#?}"), format!("{term:?}"));
}

#[test]
fn wide_tuple_clone_and_debug_complete() {
    let term = TermValue::Tuple(
        std::iter::repeat_with(|| TermValue::Nil)
            .take(WIDTH)
            .collect(),
    );
    let cloned = term.clone();
    assert!(term == cloned);
    let rendered = format!("{term:?}");
    assert_eq!(rendered.len(), 5 * WIDTH + 7);
    assert!(rendered.starts_with("Tuple([Nil, Nil"));
    assert!(rendered.ends_with("Nil])"));
    drop(rendered);
    drop(cloned);
    drop(term);
}
