//! v0.5 Phase 2 batch 2 (ETS half): coverage for `ets:insert_new/2` and
//! `ets:all/0`. Both are on the boot-critical path: `code_server` queries
//! `ets:all/0` during module management, and `global` / supervisor uses
//! `ets:insert_new/2` as the atomic insert-if-absent primitive.

use dreamvm_ets::{EtsRegistry, TableOptions, TableType};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Pid as ErlPid;

fn make_pid(id: u32) -> ErlPid {
    let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
    ErlPid::new(node, id, 0, 0)
}

fn atom_term(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
}

fn int(n: i64) -> Term {
    Term::int(n)
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

fn list_of(elems: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for e in elems.into_iter().rev() {
        acc = Term::cons(e, acc);
    }
    acc
}

fn list_to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Cons(b_h, b_t) => {
                let (head, tail) = (b_h, b_t);
                out.push(head);
                cur = tail;
            }
            ReprOwned::Nil => break,
            _ => panic!("not a proper list"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// ets:insert_new/2
// ---------------------------------------------------------------------------

#[test]
fn insert_new_inserts_when_keys_are_fresh() {
    let owner = make_pid(1);
    let mut reg = EtsRegistry::new();
    let id = reg
        .new_table(
            atom_term("t1"),
            TableOptions {
                table_type: TableType::Set,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();
    let tid = id.to_term();

    let inserted = reg
        .insert_new(&tid, &owner, tuple2(int(1), int(100)))
        .expect("insert_new must not fail on a fresh table");
    assert!(inserted, "first insert must succeed");
    let looked = reg.lookup(&tid, &owner, int(1)).unwrap();
    assert!(
        matches!(looked.view(), ReprView::Cons(_, _)),
        "key must be present"
    );
}

#[test]
fn insert_new_rejects_existing_key_and_inserts_nothing() {
    let owner = make_pid(1);
    let mut reg = EtsRegistry::new();
    let id = reg
        .new_table(
            atom_term("t2"),
            TableOptions {
                table_type: TableType::Set,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();
    let tid = id.to_term();

    reg.insert(&tid, &owner, tuple2(int(1), int(100))).unwrap();

    // The batch contains an existing key (1) AND a fresh key (2). Per OTP,
    // NOTHING is inserted; the function returns false.
    let inserted = reg
        .insert_new(
            &tid,
            &owner,
            list_of(vec![tuple2(int(1), int(999)), tuple2(int(2), int(200))]),
        )
        .unwrap();
    assert!(!inserted, "must return false when any key already exists");

    // Original (1, 100) preserved; key 2 was NOT inserted (atomic).
    let by_1 = reg.lookup(&tid, &owner, int(1)).unwrap();
    let elems_1 = list_to_vec(&by_1);
    assert_eq!(elems_1.len(), 1);
    match elems_1[0].view() {
        ReprView::Tuple(t) => match t[1].view() {
            ReprView::Int(n) => assert_eq!(n, 100, "must keep original value"),
            other => panic!("value: {other:?}"),
        },
        other => panic!("expected tuple, got {other:?}"),
    }

    let by_2 = reg.lookup(&tid, &owner, int(2)).unwrap();
    assert!(
        matches!(by_2.view(), ReprView::Nil),
        "key 2 must not have been inserted (atomic rollback)"
    );
}

#[test]
fn insert_new_rejects_internal_duplicate_in_batch() {
    let owner = make_pid(1);
    let mut reg = EtsRegistry::new();
    let id = reg
        .new_table(
            atom_term("t3"),
            TableOptions {
                table_type: TableType::Set,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();
    let tid = id.to_term();

    // Two objects in the same batch share the same key. OTP rejects this.
    let inserted = reg
        .insert_new(
            &tid,
            &owner,
            list_of(vec![tuple2(int(7), int(70)), tuple2(int(7), int(77))]),
        )
        .unwrap();
    assert!(!inserted, "must reject an internally-duplicated batch");
    let by_7 = reg.lookup(&tid, &owner, int(7)).unwrap();
    assert!(
        matches!(by_7.view(), ReprView::Nil),
        "nothing inserted on rejection"
    );
}

// ---------------------------------------------------------------------------
// ets:all/0
// ---------------------------------------------------------------------------

#[test]
fn all_table_terms_returns_named_atom_and_anon_tid() {
    let owner = make_pid(1);
    let mut reg = EtsRegistry::new();
    let named_id = reg
        .new_table(
            atom_term("a_named_table"),
            TableOptions {
                table_type: TableType::Set,
                named_table: true,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();
    let anon_id = reg
        .new_table(
            atom_term("anon_name_ignored"),
            TableOptions {
                table_type: TableType::Set,
                named_table: false,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();

    let mut terms = reg.all_table_terms();
    assert_eq!(terms.len(), 2, "must surface every table once");

    // Sort by an arbitrary stable key for assertion: we expect one atom-shaped
    // and one int-shaped (anon) entry.
    let mut atoms = 0;
    let mut ints = 0;
    for t in &terms {
        match t.view() {
            ReprView::Atom(a) => {
                atoms += 1;
                assert_eq!(a.atom().as_str(), "a_named_table");
            }
            ReprView::Int(_) | ReprView::Tuple(_) => {
                // TableId::to_term may render as an int or as a tuple wrapper
                // depending on the registry's representation -- accept either,
                // and verify it matches the anon id's own term.
                ints += 1;
                assert_eq!(*t, anon_id.to_term());
            }
            other => panic!("unexpected term shape: {other:?}"),
        }
    }
    assert_eq!(atoms, 1, "exactly one named-table atom");
    assert_eq!(ints, 1, "exactly one anonymous tid");
    let _ = named_id;
    let _ = terms.pop();
}
