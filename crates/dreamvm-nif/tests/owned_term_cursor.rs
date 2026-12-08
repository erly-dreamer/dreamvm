//! Detached term inspection and external term round trips.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use dreamvm_nif::{Atom, OwnedTerm, TermKind, TermView};
use erly_etf::{BitBinary, Term};

#[test]
fn owned_term_cursor_walks_tuple_map_and_improper_list() {
    let source = Term::Tuple(vec![Term::Map(vec![(
        Term::Atom(Atom::known("items")),
        Term::List {
            elements: vec![Term::SmallInteger(17)],
            tail: Box::new(Term::BitBinary(
                BitBinary::new(vec![0b1010_0000], 3).unwrap(),
            )),
        },
    )])]);
    let term = OwnedTerm::from_etf(&source).unwrap();
    assert_eq!(term.to_etf().unwrap(), source);
    term.with_view(|cursor| {
        let TermView::Tuple(tuple) = cursor.view(cursor.root()) else {
            panic!("expected tuple");
        };
        let map = tuple.get(0).expect("map");
        assert_eq!(cursor.kind(map), TermKind::Map);
        let (key, list) = cursor.map_entries(map).unwrap().next().unwrap();
        let TermView::Atom(key) = cursor.view(key) else {
            panic!("expected atom key");
        };
        assert!(key.is_str("items"));
        assert_eq!(cursor.kind(list), TermKind::ImproperList);
        let TermView::Cons { head, tail } = cursor.view(list) else {
            panic!("expected list cell");
        };
        assert!(matches!(cursor.view(head), TermView::Small(17)));
        assert_eq!(cursor.kind(tail), TermKind::Bitstring);
    });
    let nil = OwnedTerm::encode(&None::<i64>).unwrap();
    assert_eq!(nil.kind(), TermKind::Atom);
    assert_eq!(nil.as_atom(), Some(Atom::known("nil")));
    assert_eq!(OwnedTerm::nil().kind(), TermKind::EmptyList);
}

#[test]
fn owned_term_bytes_borrow_off_heap_and_copy_inline() {
    for size in [1, 64, 65, 4096] {
        let text = "a".repeat(size);
        let term = OwnedTerm::from(text.clone());
        let bytes = term.as_bytes_cow().unwrap();
        let string = term.as_str_cow().unwrap();
        assert_eq!(matches!(bytes, Cow::Borrowed(_)), size > 64);
        assert_eq!(matches!(string, Cow::Borrowed(_)), size > 64);
        assert_eq!(string, text);
        term.with_view(|cursor| match cursor.view(cursor.root()) {
            TermView::Bytes(bytes) => {
                assert_eq!(bytes.len(), size);
                assert_eq!(bytes.get(size - 1), Some(b'a'));
                assert_eq!(bytes.get(size), None);
            }
            _ => panic!("expected bytes"),
        });
    }
    assert_eq!(OwnedTerm::from(false).as_bool(), Some(false));
    assert_eq!(OwnedTerm::from(i64::MAX).as_i64(), Some(i64::MAX));
    assert_eq!(OwnedTerm::encode(&1.5).unwrap().as_f64(), Some(1.5));
    let pid = dreamvm_nif::Pid::new(Atom::known("other@host"), 1, 2, 3);
    assert_eq!(OwnedTerm::from(pid.clone()).as_pid(), Some(pid));
}
