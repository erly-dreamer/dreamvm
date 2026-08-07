//! v0.5 Phase 2 batch 2 (ETS half): coverage for `ets:insert_new/2` and
//! `ets:all/0`. Both are on the boot-critical path: `code_server` queries
//! `ets:all/0` during module management, and `global` / supervisor uses
//! `ets:insert_new/2` as the atomic insert-if-absent primitive.

use dreamvm_ets::{EtsRegistry, TableOptions, TableType};
use dreamvm_term::{Pid as ErlPid, ReprOwned, ReprView, Term, VmIdentityDomain};

fn make_pid(id: u32) -> ErlPid {
    test_domain().mint_pid(id, 0).expect("test pid")
}

fn test_domain() -> &'static VmIdentityDomain {
    static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
    DOMAIN.get_or_init(VmIdentityDomain::new)
}

fn new_registry() -> EtsRegistry {
    EtsRegistry::new(test_domain().clone())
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
    let mut reg = new_registry();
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
    let mut reg = new_registry();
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
fn insert_new_accepts_internal_duplicate_in_batch_last_wins() {
    // OTP does NOT reject in-batch duplicate keys. `ets_insert_new_2_list_
    // has_member` (erl_db.c) checks each key against the TABLE only, never
    // against the rest of the batch. So `insert_new([{7,70},{7,77}])` on a
    // fresh set table returns `true` and stores `{7,77}` (set last-wins).
    // Verified against OTP 29.0.5:
    //   ets:insert_new(S, [{7,70},{7,77}]) -> true, tab=[{7,77}]
    let owner = make_pid(1);
    let mut reg = new_registry();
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

    let inserted = reg
        .insert_new(
            &tid,
            &owner,
            list_of(vec![tuple2(int(7), int(70)), tuple2(int(7), int(77))]),
        )
        .unwrap();
    assert!(
        inserted,
        "OTP returns true for an internally-duplicated batch (table has no key 7)"
    );

    let by_7 = reg.lookup(&tid, &owner, int(7)).unwrap();
    let elems = list_to_vec(&by_7);
    assert_eq!(elems.len(), 1, "set keeps exactly one object for key 7");
    match elems[0].view() {
        ReprView::Tuple(t) => match t[1].view() {
            ReprView::Int(n) => assert_eq!(n, 77, "set last-wins: {{7,77}} stored, not {{7,70}}"),
            other => panic!("value: {other:?}"),
        },
        other => panic!("expected tuple, got {other:?}"),
    }
}

#[test]
fn insert_new_internal_duplicate_in_batch_blocked_only_by_table_membership() {
    // The batch-internal duplicate key is NOT rejected; only a key already in
    // the table rejects. After {a,1} exists, `insert_new([{b,_},{b,_}])` (b not
    // in table) returns true.
    //
    // OTP 29.0.5:
    //   ets:insert(S, {a,1}),
    //   true = ets:insert_new(S, [{b,2},{b,3}]),  %% b absent -> ok, last wins
    //   [{a,1},{b,3}] = lists:sort(ets:tab2list(S)).
    let owner = make_pid(1);
    let mut reg = new_registry();
    let id = reg
        .new_table(
            atom_term("t3b"),
            TableOptions {
                table_type: TableType::Set,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple2(atom_term("a"), int(1)))
        .unwrap();

    let inserted = reg
        .insert_new(
            &tid,
            &owner,
            list_of(vec![
                tuple2(atom_term("b"), int(2)),
                tuple2(atom_term("b"), int(3)),
            ]),
        )
        .unwrap();
    assert!(
        inserted,
        "fresh key b accepted despite in-batch duplication"
    );

    let by_b = list_to_vec(&reg.lookup(&tid, &owner, atom_term("b")).unwrap());
    assert_eq!(by_b.len(), 1, "set keeps one object for b");
    match by_b[0].view() {
        ReprView::Tuple(t) => match t[1].view() {
            ReprView::Int(n) => assert_eq!(n, 3, "set last-wins for b"),
            other => panic!("value: {other:?}"),
        },
        other => panic!("expected tuple, got {other:?}"),
    }
}

#[test]
fn insert_new_bag_internal_duplicate_keys_keeps_distinct_objects() {
    // bag: in-batch duplicate KEYS with distinct objects all inserted; return
    // true (no key in table).
    //
    // OTP 29.0.5:
    //   B = ets:new(b, [bag]),
    //   true = ets:insert_new(B, [{x,1},{x,2}]),
    //   [{x,1},{x,2}] = ets:tab2list(B).
    let owner = make_pid(1);
    let mut reg = new_registry();
    let id = reg
        .new_table(
            atom_term("bnew"),
            TableOptions {
                table_type: TableType::Bag,
                ..TableOptions::default()
            },
            owner.clone(),
        )
        .unwrap();
    let tid = id.to_term();

    let inserted = reg
        .insert_new(
            &tid,
            &owner,
            list_of(vec![
                tuple2(atom_term("x"), int(1)),
                tuple2(atom_term("x"), int(2)),
            ]),
        )
        .unwrap();
    assert!(inserted, "bag accepts in-batch duplicate keys");
    let by_x = list_to_vec(&reg.lookup(&tid, &owner, atom_term("x")).unwrap());
    assert_eq!(by_x.len(), 2, "bag keeps both distinct objects for key x");
}

// ---------------------------------------------------------------------------
// ets:all/0
// ---------------------------------------------------------------------------

#[test]
fn all_table_terms_returns_named_atom_and_anon_tid() {
    let owner = make_pid(1);
    let mut reg = new_registry();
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

    // We expect one atom-shaped (named) and one reference-shaped (anon) entry.
    // N5: the anonymous tid is an Erlang reference (OTP 27+), matching
    // `is_reference(ets:new(t, []))` =:= true.
    let mut atoms = 0;
    let mut refs = 0;
    for t in &terms {
        match t.view() {
            ReprView::Atom(a) => {
                atoms += 1;
                assert_eq!(a.atom().as_str(), "a_named_table");
            }
            ReprView::Ref(_) => {
                refs += 1;
                // It must be the anon table's own reference tid.
                assert_eq!(*t, reg.tid_term_for(anon_id).unwrap());
            }
            other => panic!("unexpected term shape: {other:?}"),
        }
    }
    assert_eq!(atoms, 1, "exactly one named-table atom");
    assert_eq!(refs, 1, "exactly one anonymous reference tid");
    let _ = named_id;
    let _ = terms.pop();
}
