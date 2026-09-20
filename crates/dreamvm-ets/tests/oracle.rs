//! Differential oracle tests for `dreamvm-ets`.
//!
//! Each ETS oracle entry encodes a multi-step OTP scenario (e.g. create a
//! table, insert, then assert on a lookup), not a single-BIF call. The
//! committed artifact `tests/oracles/ets_oracle.toml` records the OTP
//! verification script and expected outcome for each scenario; the matching
//! hand-written `#[test]` here drives the same sequence against the
//! `EtsRegistry` API and asserts the result. `ets_oracle_artifact_matches`
//! binds the two together: it parses the committed TOML, checks its provenance
//! against the pinned OTP version, and asserts every entry has a counterpart
//! test (so the artifact cannot drift silently from the executable spine).
//!
//! # Design
//!
//! These tests exercise the `EtsRegistry` API directly (not through the full
//! VM pipeline) because `dreamvm-ets` is at layer 7 and the oracle answers
//! per-BIF behavioural questions. Each test case constructs an `EtsRegistry`,
//! drives a sequence of operations, and asserts on the result.
//!
//! # OTP curation
//!
//! Each oracle entry was verified against the pinned OTP version (29.0.5, per
//! `tests/oracles/ets_oracle.toml` provenance) running
//! `erl -noshell -eval "<expression>, halt(0)"`. The oracle TOML records the
//! OTP verification expression as documentation.

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::NativeOutcome;
use dreamvm_ets::{AccessMode, EtsError, EtsRegistry, TableOptions, TableType};
use dreamvm_ets::{parse_table_options, term_to_list, vec_to_list};
use dreamvm_term::{Pid as ErlPid, ReprView, Term, VmIdentityDomain};
use num_bigint::BigInt as NumBigInt;
use serde::Deserialize;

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
    let a = erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap();
    Term::atom(a)
}

fn int(n: i64) -> Term {
    Term::int(n)
}

/// Construct a `Term` from a `num_bigint::BigInt`, using the eager-demote
/// invariant (demotes to `Repr::Int` when value fits in i64).
fn bigint(n: NumBigInt) -> Term {
    Term::bigint(n)
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}

fn nil() -> Term {
    Term::nil()
}

fn list(v: Vec<Term>) -> Term {
    vec_to_list(v)
}

fn term_to_list_vec(t: &Term) -> Vec<Term> {
    term_to_list(t).unwrap_or_default()
}

/// Build an improper list cons cell `[head | tail]`.
fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

// ---------------------------------------------------------------------------
// Oracle tests -- each matches an entry in ets_oracle.toml
// ---------------------------------------------------------------------------

#[test]
fn oracle_new_set_member_false_on_fresh() {
    // OTP: T = ets:new(t,[]), false = ets:member(T, 1).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.member(&tid, &owner, int(1)).unwrap();
    assert_eq!(
        result,
        atom_term("false"),
        "fresh table: member returns false"
    );
}

#[test]
fn oracle_new_bag_allows_multiple_per_key() {
    // OTP: T = ets:new(b,[bag]), ets:insert(T,{1,a}), ets:insert(T,{1,b}),
    //       2 = length(ets:lookup(T, 1)).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Bag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("b"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("b")]))
        .unwrap();
    let result = reg.lookup(&tid, &owner, int(1)).unwrap();
    let objs = term_to_list_vec(&result);
    assert_eq!(objs.len(), 2, "bag: 2 entries per key");
}

#[test]
fn oracle_new_ordered_set_first_is_smallest_key() {
    // OTP: T = ets:new(os,[ordered_set]), insert 3,1,2 -> first = 1.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("os"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(3), atom_term("c")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(2), atom_term("b")]))
        .unwrap();
    let first = reg.first(&tid, &owner).unwrap();
    assert_eq!(first, int(1));
}

#[test]
fn oracle_insert_and_lookup_set() {
    // OTP: [{42, hello}] = ets:lookup(T, 42) after insert.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let obj = tuple(vec![int(42), atom_term("hello")]);
    reg.insert(&tid, &owner, obj.clone()).unwrap();
    let result = reg.lookup(&tid, &owner, int(42)).unwrap();
    let objs = term_to_list_vec(&result);
    assert_eq!(objs, vec![obj]);
}

#[test]
fn oracle_insert_overwrites_same_key_in_set() {
    // OTP: [{1, new}] = ets:lookup(T, 1) after inserting {1,old} then {1,new}.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("old")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("new")]))
        .unwrap();
    let result = reg.lookup(&tid, &owner, int(1)).unwrap();
    let objs = term_to_list_vec(&result);
    assert_eq!(objs, vec![tuple(vec![int(1), atom_term("new")])]);
}

#[test]
fn oracle_insert_new_duplicate_batch_uses_table_collision_rules() {
    let expected = [
        (TableType::Set, vec![tuple(vec![atom_term("k"), int(2)])]),
        (
            TableType::OrderedSet,
            vec![tuple(vec![atom_term("k"), int(2)])],
        ),
        (
            TableType::Bag,
            vec![
                tuple(vec![atom_term("k"), int(1)]),
                tuple(vec![atom_term("k"), int(2)]),
            ],
        ),
        (
            TableType::DuplicateBag,
            vec![
                tuple(vec![atom_term("k"), int(1)]),
                tuple(vec![atom_term("k"), int(2)]),
                tuple(vec![atom_term("k"), int(2)]),
            ],
        ),
    ];

    for (table_type, expected_objects) in expected {
        for read_concurrency in [false, true] {
            let mut registry = new_registry();
            let owner = make_pid(1);
            let id = registry
                .new_table(
                    atom_term("insert_new_duplicates"),
                    TableOptions {
                        table_type,
                        read_concurrency,
                        ..TableOptions::default()
                    },
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let batch = list(vec![
                tuple(vec![atom_term("k"), int(1)]),
                tuple(vec![atom_term("k"), int(2)]),
                tuple(vec![atom_term("k"), int(2)]),
            ]);

            assert!(
                registry.insert_new(&tid, &owner, batch).unwrap(),
                "{table_type:?}, read_concurrency={read_concurrency}: duplicate keys within a \
                 fresh batch are not a conflict"
            );
            assert_eq!(
                term_to_list_vec(&registry.lookup(&tid, &owner, atom_term("k")).unwrap()),
                expected_objects,
                "{table_type:?}, read_concurrency={read_concurrency}: normal table collision \
                 rules apply within the batch"
            );
        }
    }
}

#[test]
fn oracle_insert_invalid_batch_inserts_nothing() {
    for table_type in [
        TableType::Set,
        TableType::OrderedSet,
        TableType::Bag,
        TableType::DuplicateBag,
    ] {
        for read_concurrency in [false, true] {
            let mut registry = new_registry();
            let owner = make_pid(1);
            let id = registry
                .new_table(
                    atom_term("insert_invalid_batch"),
                    TableOptions {
                        table_type,
                        read_concurrency,
                        ..TableOptions::default()
                    },
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let batch = list(vec![
                tuple(vec![atom_term("k"), int(1)]),
                atom_term("not_a_tuple"),
            ]);

            assert!(
                registry.insert(&tid, &owner, batch).is_err(),
                "{table_type:?}, read_concurrency={read_concurrency}: malformed batch must fail"
            );
            assert_eq!(
                registry.lookup(&tid, &owner, atom_term("k")).unwrap(),
                nil(),
                "{table_type:?}, read_concurrency={read_concurrency}: no object may be inserted \
                 before a malformed batch fails"
            );
        }
    }
}

#[test]
fn oracle_lookup_missing_key_returns_empty_list() {
    // OTP: [] = ets:lookup(T, no_such_key).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.lookup(&tid, &owner, atom_term("no_such_key")).unwrap();
    assert_eq!(result, nil());
}

#[test]
fn oracle_member_false_before_insert() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.member(&tid, &owner, atom_term("no_key")).unwrap();
    assert_eq!(result, atom_term("false"));
}

#[test]
fn oracle_member_true_after_insert() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("key_x"), atom_term("val")]),
    )
    .unwrap();
    let result = reg.member(&tid, &owner, atom_term("key_x")).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn oracle_delete_key_removes_entry() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("del_key"), atom_term("val")]),
    )
    .unwrap();
    reg.delete_key(&tid, &owner, atom_term("del_key")).unwrap();
    let result = reg.lookup(&tid, &owner, atom_term("del_key")).unwrap();
    assert_eq!(result, nil());
}

#[test]
fn oracle_lookup_element_returns_nth_element() {
    // OTP: second = ets:lookup_element(T, elem_key, 3).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let obj = tuple(vec![
        atom_term("elem_key"),
        atom_term("first"),
        atom_term("second"),
    ]);
    reg.insert(&tid, &owner, obj).unwrap();
    let result = reg
        .lookup_element(&tid, &owner, atom_term("elem_key"), 3)
        .unwrap();
    assert_eq!(result, atom_term("second"));
}

#[test]
fn oracle_lookup_element_bad_pos_raises_badarg() {
    // OTP: raises error:badarg when pos > tuple_size.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![atom_term("k"), atom_term("v")]))
        .unwrap();
    let result = reg.lookup_element(&tid, &owner, atom_term("k"), 99);
    assert!(result.is_err());
}

#[test]
fn oracle_ordered_set_next_traversal() {
    // OTP: 1 = first, 2 = next(T, 1), '$end_of_table' = next(T, 2).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("ot"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(2), atom_term("b")]))
        .unwrap();
    assert_eq!(reg.first(&tid, &owner).unwrap(), int(1));
    assert_eq!(reg.next(&tid, &owner, int(1)).unwrap(), int(2));
    assert_eq!(
        reg.next(&tid, &owner, int(2)).unwrap(),
        atom_term("$end_of_table")
    );
}

// ===========================================================================
// Safe traversal (ets.erl module doc, "safe traversal")
// ===========================================================================
//
// A table traversal not done in a SAFE way, on a table where keys are inserted
// or deleted during it, may miss any key, find any key more than once, or fail
// with badarg. A traversal is safe if the table is an `ordered_set`, or the
// whole traversal is one ETS call, or `safe_fixtable/2` is held for its
// duration.
//
// DREAM's hash backend is an indexed map whose erase swaps the last entry into
// the freed slot -- an unrelated key moves, which is exactly one of the
// outcomes the doc permits on an UNSAFE traversal. These tests are the other
// side of that: the three safe cases, held to OTP's answers, with the same
// order-independent projections the oracle entries use (hash iteration order is
// unspecified in both VMs).
//
// See `tests/oracles/ets_oracle.toml`, the "SAFE TRAVERSAL" block.

/// Create a public table of `table_type` named `name`, prefilled with
/// `{K, K}` for every `K` in `keys`.
fn traversal_table(
    reg: &mut EtsRegistry,
    owner: &ErlPid,
    name: &str,
    table_type: TableType,
    keys: impl IntoIterator<Item = i64>,
) -> Term {
    let opts = TableOptions {
        table_type,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let tid = reg
        .new_table(atom_term(name), opts, owner.clone())
        .unwrap()
        .to_term();
    for k in keys {
        reg.insert(&tid, owner, tuple(vec![int(k), int(k)]))
            .unwrap();
    }
    tid
}

/// Walk the whole table with `first/1` + `next/2`, returning the keys seen in
/// walk order. With `delete_current`, each key is deleted BEFORE its successor
/// is requested -- the canonical `safe_fixtable/2` delete-while-traversing loop,
/// and the one that needs the erased key to survive as a `next/2` anchor.
fn walk_keys(reg: &EtsRegistry, tid: &Term, owner: &ErlPid, delete_current: bool) -> Vec<i64> {
    let mut seen = Vec::new();
    let mut key = reg.first(tid, owner).unwrap();
    loop {
        match key.view() {
            ReprView::Atom(a) if a.atom().as_str() == "$end_of_table" => break,
            ReprView::Int(n) => seen.push(n),
            other => panic!("unexpected traversal key: {other:?}"),
        }
        if delete_current {
            reg.delete_key(tid, owner, key.clone()).unwrap();
        }
        key = reg.next(tid, owner, key).unwrap();
        // A traversal that revisits a key would loop forever; bound it at a
        // length no correct walk of these fixtures can reach.
        assert!(seen.len() <= 200, "traversal did not terminate: {seen:?}");
    }
    seen
}

fn size_of(reg: &EtsRegistry, tid: &Term, owner: &ErlPid) -> i64 {
    match reg.info_item(tid, owner, "size").unwrap().view() {
        ReprView::Int(n) => n,
        other => panic!("ets:info(T, size) returned {other:?}"),
    }
}

fn fix(reg: &EtsRegistry, tid: &Term, owner: &ErlPid, on: bool) {
    let flag = atom_term(if on { "true" } else { "false" });
    assert_eq!(
        reg.safe_fixtable(tid, owner, &flag).unwrap(),
        atom_term("true")
    );
}

/// The `[{{'$1', '_'}, [], ['$1']}]` key-projecting match spec.
fn key_projection_spec() -> Term {
    list(vec![tuple(vec![
        tuple(vec![atom_term("$1"), atom_term("_")]),
        nil(),
        list(vec![atom_term("$1")]),
    ])])
}

fn sorted_unique(mut keys: Vec<i64>) -> Vec<i64> {
    keys.sort_unstable();
    keys.dedup();
    keys
}

#[test]
fn oracle_hash_walk_visits_every_key_exactly_once() {
    // OTP: {50, true} = {length(Seen), lists:usort(Seen) =:= lists:seq(1,50)}.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "walk_set", TableType::Set, 1..=50);

    let seen = walk_keys(&reg, &tid, &owner, false);
    assert_eq!(seen.len(), 50);
    assert_eq!(sorted_unique(seen), (1..=50).collect::<Vec<_>>());
}

#[test]
fn oracle_duplicate_bag_walk_visits_every_key_exactly_once() {
    // OTP: {20, true, 40}. next/2 steps to the next KEY, not the next object.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::DuplicateBag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let tid = reg
        .new_table(atom_term("walk_dbag"), opts, owner.clone())
        .unwrap()
        .to_term();
    for k in 1i64..=20 {
        for v in ["a", "b"] {
            reg.insert(&tid, &owner, tuple(vec![int(k), atom_term(v)]))
                .unwrap();
        }
    }

    let seen = walk_keys(&reg, &tid, &owner, false);
    assert_eq!(seen.len(), 20);
    assert_eq!(sorted_unique(seen), (1..=20).collect::<Vec<_>>());
    assert_eq!(size_of(&reg, &tid, &owner), 40);
}

#[test]
fn oracle_ordered_set_walk_deleting_current_key_visits_every_key() {
    // SAFE CASE 1. OTP: {50, true, 0}. `ordered_set`'s next/2 returns the least
    // key greater than its argument whether or not that argument is still in
    // the table, so deleting the cursor cannot break the walk.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "walk_oset", TableType::OrderedSet, 1..=50);

    let seen = walk_keys(&reg, &tid, &owner, true);
    assert_eq!(seen, (1..=50).collect::<Vec<_>>());
    assert_eq!(size_of(&reg, &tid, &owner), 0);
}

#[test]
fn oracle_select_traversal_returns_every_key_exactly_once() {
    // SAFE CASE 2. OTP: {50, true}. The whole traversal is one ETS call.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "sel_set", TableType::Set, 1..=50);

    let keys = term_to_list_vec(&reg.select(&tid, &owner, &key_projection_spec()).unwrap());
    let keys: Vec<i64> = keys
        .iter()
        .map(|k| match k.view() {
            ReprView::Int(n) => n,
            other => panic!("unexpected select result element: {other:?}"),
        })
        .collect();
    assert_eq!(keys.len(), 50);
    assert_eq!(sorted_unique(keys), (1..=50).collect::<Vec<_>>());
}

#[test]
fn oracle_fixed_hash_walk_deleting_current_key_visits_every_key() {
    // SAFE CASE 3. OTP: {50, true, 0}. This is the pattern fixation exists for:
    // the walk deletes the key it is standing on and then asks that same key for
    // its successor, so the erased key has to remain reachable as an anchor.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "fix_walk", TableType::Set, 1..=50);

    fix(&reg, &tid, &owner, true);
    let seen = walk_keys(&reg, &tid, &owner, true);
    fix(&reg, &tid, &owner, false);

    assert_eq!(seen.len(), 50);
    assert_eq!(sorted_unique(seen), (1..=50).collect::<Vec<_>>());
    assert_eq!(size_of(&reg, &tid, &owner), 0);
}

#[test]
fn oracle_fixed_hash_walk_deleting_other_keys_visits_no_deleted_key() {
    // SAFE CASE 3. OTP: {25, true, 25}. Deleting keys ahead of the cursor
    // removes exactly those keys from the walk and displaces no other.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "fix_walk_other", TableType::Set, 1..=50);

    fix(&reg, &tid, &owner, true);
    for k in (2..=50).step_by(2) {
        reg.delete_key(&tid, &owner, int(k)).unwrap();
    }
    let seen = walk_keys(&reg, &tid, &owner, false);
    fix(&reg, &tid, &owner, false);

    assert_eq!(seen.len(), 25);
    assert_eq!(
        sorted_unique(seen),
        (1..=49).step_by(2).collect::<Vec<i64>>()
    );
    assert_eq!(size_of(&reg, &tid, &owner), 25);
}

#[test]
fn oracle_fixed_hash_deleted_key_is_invisible_to_every_other_read() {
    // OTP: {{[], false, 9, 9}, {[], false, 9}}. A key erased under a fix is
    // retained only as a traversal anchor; every other read must not see it,
    // during the fix or after it.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "fix_hidden", TableType::Set, 1..=10);

    fix(&reg, &tid, &owner, true);
    reg.delete_key(&tid, &owner, int(3)).unwrap();

    assert_eq!(reg.lookup(&tid, &owner, int(3)).unwrap(), nil());
    assert_eq!(
        reg.member(&tid, &owner, int(3)).unwrap(),
        atom_term("false")
    );
    assert_eq!(size_of(&reg, &tid, &owner), 9);
    assert_eq!(
        term_to_list_vec(&reg.select(&tid, &owner, &key_projection_spec()).unwrap()).len(),
        9
    );

    fix(&reg, &tid, &owner, false);

    assert_eq!(reg.lookup(&tid, &owner, int(3)).unwrap(), nil());
    assert_eq!(
        reg.member(&tid, &owner, int(3)).unwrap(),
        atom_term("false")
    );
    assert_eq!(size_of(&reg, &tid, &owner), 9);
}

#[test]
fn oracle_fixed_hash_reinserting_a_deleted_key_makes_it_live_again() {
    // OTP: {10, true, 10, [{3, revived}]}. Re-inserting restores the retained
    // slot in place; the walk sees the key exactly once, not twice.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "fix_revive", TableType::Set, 1..=10);

    fix(&reg, &tid, &owner, true);
    reg.delete_key(&tid, &owner, int(3)).unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(3), atom_term("revived")]))
        .unwrap();
    let seen = walk_keys(&reg, &tid, &owner, false);
    fix(&reg, &tid, &owner, false);

    assert_eq!(seen.len(), 10);
    assert_eq!(sorted_unique(seen), (1..=10).collect::<Vec<_>>());
    assert_eq!(size_of(&reg, &tid, &owner), 10);
    assert_eq!(
        reg.lookup(&tid, &owner, int(3)).unwrap(),
        list(vec![tuple(vec![int(3), atom_term("revived")])])
    );
}

#[test]
fn oracle_fixed_hash_delete_all_objects_leaves_an_empty_walk() {
    // OTP: {[], 0, []}. `delete_all_objects` under a fix retains every slot,
    // so the walk has to see none of them and terminate at once.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = traversal_table(&mut reg, &owner, "fix_clear", TableType::Set, 1..=10);

    fix(&reg, &tid, &owner, true);
    reg.delete_all_objects(&tid, &owner).unwrap();
    let seen = walk_keys(&reg, &tid, &owner, false);
    fix(&reg, &tid, &owner, false);

    assert!(seen.is_empty());
    assert_eq!(size_of(&reg, &tid, &owner), 0);
    assert_eq!(reg.tab2list(&tid, &owner).unwrap(), nil());
}

#[test]
fn oracle_first_on_empty_table() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("e"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.first(&tid, &owner).unwrap();
    assert_eq!(result, atom_term("$end_of_table"));
}

// ---------------------------------------------------------------------------
// ets:info(T, write_concurrency) read-back over the full
// table_type x access x option matrix.
//
// The introspection value is NOT a naive echo of the stored option: OTP derives
// it from the table's status flags (`erl_db.c::db_table_info` lines 5483-5496),
// which encode the *eligibility* of fine-grained locking. Three rules apply:
//   - a `private` table always reports `false` -- the fine-lock status flags are
//     only set for non-private tables (`erl_db.c::ets_new_2` lines 2717, 2743);
//   - `ordered_set` rejects the `{debug_hash_fixed_number_of_locks, N}` tuple at
//     creation with `badarg` (line 2726 for the CA-tree path, line 2755 for the
//     tree-table fallback) -- the tuple is hash-only;
//   - otherwise the requested form is reflected (`true` / `false` / `auto` /
//     tuple).
// The `N` in the tuple is reduced to the hash backend's actual `nlocks`
// (`max(64, round_down_pow2(N))`; `erl_db_hash.c` lines 1044-1049), so N=64 -> 64
// (see oracle_write_concurrency_explicit_locks_are_reduced for the reduction).
//
// OTP 29.0.5 ground truth (escript probe, run under LANG=C.UTF-8 LC_ALL=C.UTF-8,
// enumerating `[Type, Access, {write_concurrency, Opt}]` and calling
// `ets:info(T, write_concurrency)`, catching badarg):
//   hash type (set|bag|duplicate_bag) + public|protected:
//     true->true, false->false, auto->auto, {dhfnol,64}->{dhfnol,64}
//   hash type + private:               every option -> false
//   ordered_set + public|protected:    true->true, false->false, auto->auto,
//                                       {dhfnol,64}-> badarg at creation
//   ordered_set + private:             true|false|auto -> false,
//                                       {dhfnol,64}-> badarg at creation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum WcOpt {
    True,
    False,
    Auto,
    Locks64,
}

fn wc_option_tuple(o: WcOpt) -> Term {
    let val = match o {
        WcOpt::True => atom_term("true"),
        WcOpt::False => atom_term("false"),
        WcOpt::Auto => atom_term("auto"),
        WcOpt::Locks64 => tuple(vec![atom_term("debug_hash_fixed_number_of_locks"), int(64)]),
    };
    tuple(vec![atom_term("write_concurrency"), val])
}

fn table_type_atom(t: TableType) -> Term {
    atom_term(match t {
        TableType::Set => "set",
        TableType::Bag => "bag",
        TableType::DuplicateBag => "duplicate_bag",
        TableType::OrderedSet => "ordered_set",
    })
}

fn access_atom(a: AccessMode) -> Term {
    atom_term(match a {
        AccessMode::Public => "public",
        AccessMode::Protected => "protected",
        AccessMode::Private => "private",
    })
}

/// Pinned OTP 29.0.5 `ets:info(T, write_concurrency)` for one matrix cell, or
/// `None` when table creation raises `badarg`. Mirrors the ground-truth table
/// documented above.
fn expected_write_concurrency(ty: TableType, access: AccessMode, o: WcOpt) -> Option<Term> {
    // ordered_set + explicit lock tuple is rejected at creation for every
    // access mode.
    if matches!(ty, TableType::OrderedSet) && matches!(o, WcOpt::Locks64) {
        return None;
    }
    if matches!(access, AccessMode::Private) {
        return Some(atom_term("false"));
    }
    Some(match o {
        WcOpt::True => atom_term("true"),
        WcOpt::False => atom_term("false"),
        WcOpt::Auto => atom_term("auto"),
        WcOpt::Locks64 => tuple(vec![atom_term("debug_hash_fixed_number_of_locks"), int(64)]),
    })
}

#[test]
fn oracle_write_concurrency_info_matrix() {
    let types = [
        TableType::Set,
        TableType::OrderedSet,
        TableType::Bag,
        TableType::DuplicateBag,
    ];
    let accesses = [
        AccessMode::Public,
        AccessMode::Protected,
        AccessMode::Private,
    ];
    let options = [WcOpt::True, WcOpt::False, WcOpt::Auto, WcOpt::Locks64];

    for ty in types {
        for access in accesses {
            for o in options {
                let opts_list = list(vec![
                    table_type_atom(ty),
                    access_atom(access),
                    wc_option_tuple(o),
                ]);
                let parsed = parse_table_options(&opts_list);
                match expected_write_concurrency(ty, access, o) {
                    None => {
                        assert_eq!(
                            parsed,
                            Err(EtsError::BadArg),
                            "cell {ty:?}/{access:?}/{o:?}: OTP raises badarg at creation"
                        );
                    }
                    Some(exp) => {
                        let opts = parsed.unwrap_or_else(|e| {
                            panic!("cell {ty:?}/{access:?}/{o:?}: unexpected parse error {e:?}")
                        });
                        let mut reg = new_registry();
                        let owner = make_pid(1);
                        let tid = reg
                            .new_table(atom_term("wc"), opts, owner.clone())
                            .unwrap_or_else(|e| {
                                panic!("cell {ty:?}/{access:?}/{o:?}: new_table failed {e:?}")
                            })
                            .to_term();
                        let got = reg.info_item(&tid, &owner, "write_concurrency").unwrap();
                        assert_eq!(got, exp, "cell {ty:?}/{access:?}/{o:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn oracle_write_concurrency_explicit_locks_are_reduced() {
    // OTP reduces `{debug_hash_fixed_number_of_locks, N}` to the hash backend's
    // actual lock count: N is rounded DOWN to the nearest power of two and
    // clamped up to a 64 floor (erl_db_hash.c lines 1044-1049,
    // NLOCKS_WITH_ITEM_COUNTERS = 64). ets:info(T, write_concurrency) echoes the
    // reduced count. Ground truth (OTP 29.0.5 escript probe, set/public):
    //   N in {1,2,3,63,64,65,100,127} -> 64
    //   N=128|129|255 -> 128   N=256 -> 256   N=1000 -> 512   N=1024 -> 1024
    //   N=16383 -> 8192   N=16384|32767 -> 16384   N=32768 -> 32768
    let cases = [
        (1i64, 64i64),
        (2, 64),
        (63, 64),
        (64, 64),
        (65, 64),
        (127, 64),
        (128, 128),
        (129, 128),
        (255, 128),
        (256, 256),
        (1000, 512),
        (1024, 1024),
        (16383, 8192),
        (16384, 16384),
        (32767, 16384),
        (32768, 32768),
    ];
    for (requested, reduced) in cases {
        let opts_list = list(vec![
            atom_term("set"),
            atom_term("public"),
            tuple(vec![
                atom_term("write_concurrency"),
                tuple(vec![
                    atom_term("debug_hash_fixed_number_of_locks"),
                    int(requested),
                ]),
            ]),
        ]);
        let opts = parse_table_options(&opts_list)
            .unwrap_or_else(|e| panic!("N={requested}: unexpected parse error {e:?}"));
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = reg
            .new_table(atom_term("wc"), opts, owner.clone())
            .unwrap()
            .to_term();
        let got = reg.info_item(&tid, &owner, "write_concurrency").unwrap();
        assert_eq!(
            got,
            tuple(vec![
                atom_term("debug_hash_fixed_number_of_locks"),
                int(reduced)
            ]),
            "N={requested} must report reduced nlocks {reduced}"
        );
    }
}

#[test]
fn oracle_write_concurrency_explicit_locks_out_of_range_badarg() {
    // OTP requires the explicit lock count in [1, 32768]; outside the range the
    // option loop breaks -> badarg (erl_db.c::ets_new_2 lines 2645-2646).
    // Ground truth (OTP 29.0.5 escript probe): N in {0, 32769, 100000} -> badarg.
    for n in [0i64, 32769, 100000] {
        let opts_list = list(vec![
            atom_term("set"),
            atom_term("public"),
            tuple(vec![
                atom_term("write_concurrency"),
                tuple(vec![atom_term("debug_hash_fixed_number_of_locks"), int(n)]),
            ]),
        ]);
        assert_eq!(
            parse_table_options(&opts_list),
            Err(EtsError::BadArg),
            "N={n} is out of [1, 32768] and must raise badarg"
        );
    }
}

// ---------------------------------------------------------------------------
// OTP-25 combined iterate+lookup family + delete_all_objects/1.
// Shapes pinned live against OTP 29.0.5 (see ets_oracle.toml entries).
// ---------------------------------------------------------------------------

fn ordered_set_tid(reg: &mut EtsRegistry, owner: &ErlPid) -> Term {
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    reg.new_table(atom_term("os"), opts, owner.clone())
        .unwrap()
        .to_term()
}

#[test]
fn oracle_first_lookup_next_lookup_ordered_set_forward() {
    // OTP: {a,[{a,1}]} = first_lookup, {b,[{b,2}]} = next_lookup(.,a),
    //      '$end_of_table' = next_lookup(.,c).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_tid(&mut reg, &owner);
    for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
        reg.insert(&tid, &owner, tuple(vec![atom_term(k), int(v)]))
            .unwrap();
    }
    assert_eq!(
        reg.first_lookup(&tid, &owner).unwrap(),
        tuple(vec![
            atom_term("a"),
            list(vec![tuple(vec![atom_term("a"), int(1)])])
        ])
    );
    assert_eq!(
        reg.next_lookup(&tid, &owner, atom_term("a")).unwrap(),
        tuple(vec![
            atom_term("b"),
            list(vec![tuple(vec![atom_term("b"), int(2)])])
        ])
    );
    assert_eq!(
        reg.next_lookup(&tid, &owner, atom_term("c")).unwrap(),
        atom_term("$end_of_table")
    );
}

#[test]
fn oracle_last_lookup_prev_lookup_ordered_set_reverse() {
    // OTP: {c,[{c,3}]} = last_lookup, {b,[{b,2}]} = prev_lookup(.,c),
    //      '$end_of_table' = prev_lookup(.,a).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_tid(&mut reg, &owner);
    for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
        reg.insert(&tid, &owner, tuple(vec![atom_term(k), int(v)]))
            .unwrap();
    }
    assert_eq!(
        reg.last_lookup(&tid, &owner).unwrap(),
        tuple(vec![
            atom_term("c"),
            list(vec![tuple(vec![atom_term("c"), int(3)])])
        ])
    );
    assert_eq!(
        reg.prev_lookup(&tid, &owner, atom_term("c")).unwrap(),
        tuple(vec![
            atom_term("b"),
            list(vec![tuple(vec![atom_term("b"), int(2)])])
        ])
    );
    assert_eq!(
        reg.prev_lookup(&tid, &owner, atom_term("a")).unwrap(),
        atom_term("$end_of_table")
    );
}

#[test]
fn oracle_first_lookup_empty_is_end_of_table() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_tid(&mut reg, &owner);
    assert_eq!(
        reg.first_lookup(&tid, &owner).unwrap(),
        atom_term("$end_of_table")
    );
    assert_eq!(
        reg.last_lookup(&tid, &owner).unwrap(),
        atom_term("$end_of_table")
    );
}

#[test]
fn oracle_first_lookup_set_wraps_single_object_in_list() {
    // OTP: {k,[{k,42}]} = ets:first_lookup(T) on a set table.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("s"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![atom_term("k"), int(42)]))
        .unwrap();
    assert_eq!(
        reg.first_lookup(&tid, &owner).unwrap(),
        tuple(vec![
            atom_term("k"),
            list(vec![tuple(vec![atom_term("k"), int(42)])])
        ])
    );
}

#[test]
fn oracle_first_lookup_bag_returns_all_objects() {
    // OTP: {a,[{a,1},{a,2}]} = ets:first_lookup(T) on a bag table.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Bag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("b"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![atom_term("a"), int(1)]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![atom_term("a"), int(2)]))
        .unwrap();
    assert_eq!(
        reg.first_lookup(&tid, &owner).unwrap(),
        tuple(vec![
            atom_term("a"),
            list(vec![
                tuple(vec![atom_term("a"), int(1)]),
                tuple(vec![atom_term("a"), int(2)]),
            ])
        ])
    );
}

#[test]
fn oracle_delete_all_objects_clears_and_keeps_table() {
    // OTP: true = delete_all_objects, then size 0, first '$end_of_table',
    //      and a fresh insert is visible (the table survives).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_tid(&mut reg, &owner);
    for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
        reg.insert(&tid, &owner, tuple(vec![atom_term(k), int(v)]))
            .unwrap();
    }
    assert_eq!(
        reg.delete_all_objects(&tid, &owner).unwrap(),
        atom_term("true")
    );
    assert_eq!(reg.info_item(&tid, &owner, "size").unwrap(), int(0));
    assert_eq!(reg.first(&tid, &owner).unwrap(), atom_term("$end_of_table"));
    assert_eq!(
        reg.first_lookup(&tid, &owner).unwrap(),
        atom_term("$end_of_table")
    );
    reg.insert(&tid, &owner, tuple(vec![atom_term("z"), int(9)]))
        .unwrap();
    assert_eq!(
        reg.first_lookup(&tid, &owner).unwrap(),
        tuple(vec![
            atom_term("z"),
            list(vec![tuple(vec![atom_term("z"), int(9)])])
        ])
    );
}

#[test]
fn oracle_tab2list_length() {
    // OTP: 2 = length(ets:tab2list(T)) after 2 inserts.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![atom_term("t1"), atom_term("a")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![atom_term("t2"), atom_term("b")]))
        .unwrap();
    let all = reg.tab2list(&tid, &owner).unwrap();
    let items = term_to_list_vec(&all);
    assert_eq!(items.len(), 2);
}

#[test]
fn oracle_info_size_zero_on_new_table() {
    // OTP: 0 = ets:info(T, size).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let size = reg.info_item(&tid, &owner, "size").unwrap();
    assert_eq!(size, int(0));
}

#[test]
fn oracle_info_type_set() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let typ = reg.info_item(&tid, &owner, "type").unwrap();
    assert!(matches!(typ.view(), ReprView::Atom(_)));
    // Verify it is the "set" atom.
    let ReprView::Atom(a) = typ.view() else {
        panic!()
    };
    assert_eq!(a.atom().as_str(), "set");
}

#[test]
fn oracle_info_type_ordered_set() {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let typ = reg.info_item(&tid, &owner, "type").unwrap();
    let ReprView::Atom(a) = typ.view() else {
        panic!()
    };
    assert_eq!(a.atom().as_str(), "ordered_set");
}

#[test]
fn oracle_select_match_all() {
    // OTP: 3 = length(ets:select(T, [{{'_','_'},[],['$_']}])).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    for i in 1i64..=3 {
        reg.insert(&tid, &owner, tuple(vec![int(i), atom_term("v")]))
            .unwrap();
    }
    let head = tuple(vec![atom_term("_"), atom_term("_")]);
    let clause = tuple(vec![head, nil(), list(vec![atom_term("$_")])]);
    let spec = list(vec![clause]);
    let result = reg.select(&tid, &owner, &spec).unwrap();
    let items = term_to_list_vec(&result);
    assert_eq!(items.len(), 3);
}

#[test]
fn oracle_select_with_guard_filters() {
    // OTP: 2 = length(ets:select(T, [{{'$1','_'},[{'>','$1',3}],['$_']}])).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    for i in 1i64..=5 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term(">"), atom_term("$1"), int(3)]);
    let clause = tuple(vec![head, list(vec![guard]), list(vec![atom_term("$_")])]);
    let spec = list(vec![clause]);
    let result = reg.select(&tid, &owner, &spec).unwrap();
    let items = term_to_list_vec(&result);
    assert_eq!(items.len(), 2); // keys 4 and 5
}

#[test]
fn oracle_select_map_pattern_subset_match_and_body_construct() {
    // OTP 29.0.5 (real ets:select over map-valued objects):
    //   ets:insert(T, {1, #{role=>admin, age=>30}}), {2,user/25}, {3,admin/40}.
    //   ets:select(T, [{{'$1', #{role=>admin, age=>'$2'}}, [], [{{'$1','$2'}}]}])
    //     -> [{1,30},{3,40}]  (subset map head binds the value sub-pattern,
    //        the double-tuple-wrap body constructs {Key, Age}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let mk_val = |role: &str, age: i64| {
        Term::map_from_pairs(vec![
            (atom_term("role"), atom_term(role)),
            (atom_term("age"), int(age)),
        ])
    };
    reg.insert(&tid, &owner, tuple(vec![int(1), mk_val("admin", 30)]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(2), mk_val("user", 25)]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(3), mk_val("admin", 40)]))
        .unwrap();

    // Head `{'$1', #{role=>admin, age=>'$2'}}`: subset map pattern with a
    // literal `role` and a bound `age`. Body `[{{'$1','$2'}}]`: double-wrap
    // tuple constructor.
    let map_pat = Term::map_from_pairs(vec![
        (atom_term("role"), atom_term("admin")),
        (atom_term("age"), atom_term("$2")),
    ]);
    let head = tuple(vec![atom_term("$1"), map_pat]);
    let body = tuple(vec![tuple(vec![atom_term("$1"), atom_term("$2")])]);
    let clause = tuple(vec![head, nil(), list(vec![body])]);
    let result = reg.select(&tid, &owner, &list(vec![clause])).unwrap();

    let mut items = term_to_list_vec(&result);
    // Order is table-internal; sort by the first tuple element for a stable
    // assertion.
    items.sort_by_key(first_int);
    assert_eq!(items.len(), 2, "only the two admin rows match");
    assert_eq!(items[0], tuple(vec![int(1), int(30)]));
    assert_eq!(items[1], tuple(vec![int(3), int(40)]));
}

/// Extract the first element of a 2-tuple term as an i64 (test helper for the
/// map-select sort above).
fn first_int(t: &Term) -> i64 {
    if let ReprView::Tuple(elems) = t.view()
        && let ReprView::Int(n) = elems[0].view()
    {
        return n;
    }
    i64::MIN
}

#[test]
fn oracle_select_is_integer_guard_matches_bignum() {
    // OTP 29.0.5:
    //   Big = 1 bsl 65,
    //   ets:insert(T, {Big, big}),
    //   [{Big, big}] = ets:select(T, [{{'$1','_'},[{is_integer,'$1'}],['$_']}]).
    // `is_integer/1` is true for bignums; verified live: is_integer(1 bsl 65)
    // is `true`. DREAM's eager-demote invariant means a value this large is
    // stored as Repr::BigInt, so the guard must accept BigInt or the row is
    // silently dropped (BEAM divergence). OTP source: erl_db_util.c
    // matchIsInteger -> is_integer(term).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let big = bigint(NumBigInt::from(1u8) << 65);
    assert!(
        matches!(big.view(), ReprView::BigInt(_)),
        "1 bsl 65 must store as Repr::BigInt under the eager-demote invariant"
    );
    reg.insert(&tid, &owner, tuple(vec![big.clone(), atom_term("big")]))
        .unwrap();
    // Also insert an atom-keyed row to prove the guard discriminates.
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("notint"), atom_term("nope")]),
    )
    .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term("is_integer"), atom_term("$1")]);
    let clause = tuple(vec![head, list(vec![guard]), list(vec![atom_term("$_")])]);
    let spec = list(vec![clause]);
    let result = reg.select(&tid, &owner, &spec).unwrap();
    let items = term_to_list_vec(&result);
    assert_eq!(items.len(), 1, "only the bignum row matches is_integer");
    assert_eq!(items[0], tuple(vec![big, atom_term("big")]));
}

#[test]
fn oracle_select_is_number_guard_matches_bignum() {
    // OTP 29.0.5: `is_number/1` is true for bignums; verified live:
    // is_number(1 bsl 65) is `true`. Same eager-demote reasoning as
    // is_integer. OTP source: erl_db_util.c matchIsNumber -> is_number(term).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let big = bigint(NumBigInt::from(1u8) << 65);
    reg.insert(&tid, &owner, tuple(vec![big.clone(), atom_term("big")]))
        .unwrap();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("notnum"), atom_term("nope")]),
    )
    .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term("is_number"), atom_term("$1")]);
    let clause = tuple(vec![head, list(vec![guard]), list(vec![atom_term("$_")])]);
    let spec = list(vec![clause]);
    let result = reg.select(&tid, &owner, &spec).unwrap();
    let items = term_to_list_vec(&result);
    assert_eq!(items.len(), 1, "only the bignum row matches is_number");
    assert_eq!(items[0], tuple(vec![big, atom_term("big")]));
}

/// Shared fixture for the is_record oracle tests: a public set table
/// holding {foo,1,2}, {bar,1}, and {baz}.
fn is_record_table(reg: &mut EtsRegistry, owner: &ErlPid) -> Term {
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, owner, tuple(vec![atom_term("foo"), int(1), int(2)]))
        .unwrap();
    reg.insert(&tid, owner, tuple(vec![atom_term("bar"), int(1)]))
        .unwrap();
    reg.insert(&tid, owner, tuple(vec![atom_term("baz")]))
        .unwrap();
    tid
}

#[test]
fn oracle_select_is_record_guard_matches_tag_and_size() {
    // OTP 29.0.5 (escript probe):
    //   [{foo,1,2}] = ets:select(T, [{'$1',[{is_record,'$1',foo,3}],['$1']}]),
    //   []          = ets:select(T, [{'$1',[{is_record,'$1',foo,2}],['$1']}]),
    //   [{baz}]     = ets:select(T, [{'$1',[{is_record,'$1',baz,1}],['$1']}]),
    //   []          = ets:select(T, [{'$1',[{is_record,'$1',foo,bar}],['$1']}]).
    // OTP source: guard_tab[] am_is_record / is_record_3
    // (erl_db_util.c line 671); erl_bif_op.c is_record_3 tuple arm
    // (line 325): exact-arity + first-element-tag test. An atom Size selects
    // the native-record arm, which is false for every tuple record.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = is_record_table(&mut reg, &owner);

    let select_with_guard = |reg: &EtsRegistry, tag: &str, size: Term| {
        let guard = tuple(vec![
            atom_term("is_record"),
            atom_term("$1"),
            atom_term(tag),
            size,
        ]);
        let clause = tuple(vec![
            atom_term("$1"),
            list(vec![guard]),
            list(vec![atom_term("$1")]),
        ]);
        let result = reg.select(&tid, &owner, &list(vec![clause])).unwrap();
        term_to_list_vec(&result)
    };

    let foo3 = select_with_guard(&reg, "foo", int(3));
    assert_eq!(foo3, vec![tuple(vec![atom_term("foo"), int(1), int(2)])]);

    let foo2 = select_with_guard(&reg, "foo", int(2));
    assert!(foo2.is_empty(), "size test is exact: arity 3 != Size 2");

    let baz1 = select_with_guard(&reg, "baz", int(1));
    assert_eq!(baz1, vec![tuple(vec![atom_term("baz")])]);

    // Atom Size: OTP's native-record arm, false for every tuple record.
    let atom_size = select_with_guard(&reg, "foo", atom_term("bar"));
    assert!(
        atom_size.is_empty(),
        "atom Size (native-record arm) must be false for tuple records"
    );
}

#[test]
fn oracle_select_is_record_2arity_guard_raises_badarg() {
    // OTP 29.0.5 (escript probe): the 3-element guard form
    // {is_record,'$1',foo} raises error:badarg from ets:select --
    // guard_tab[] has no is_record/2 entry (erlang:match_spec_test reports
    // "Function is_record/2 does_not_exist."), even though the call form
    // erlang:is_record/2 exists and returns true for {foo,1,2}.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = is_record_table(&mut reg, &owner);

    let guard = tuple(vec![
        atom_term("is_record"),
        atom_term("$1"),
        atom_term("foo"),
    ]);
    let clause = tuple(vec![
        atom_term("$1"),
        list(vec![guard]),
        list(vec![atom_term("$1")]),
    ]);
    assert!(
        reg.select(&tid, &owner, &list(vec![clause])).is_err(),
        "the 2-arity is_record guard form must raise badarg from select"
    );
}

#[test]
fn oracle_select_is_record_runtime_badarg_is_guard_fail() {
    // OTP 29.0.5 (escript probe): a runtime badarg inside is_record_3
    // fails the guard (row excluded), it does NOT propagate out of select:
    //   [] = ets:select(T, [{'$1',[{is_record,'$1',42,3}],['$1']}]),
    //   [] = ets:select(T, [{'$1',[{is_record,'$1',foo,3.0}],['$1']}]).
    // OTP source: db_prog_match matchCatch semantics -- a guard BIF error
    // becomes guard-fail.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = is_record_table(&mut reg, &owner);

    let select_with_guard = |reg: &EtsRegistry, tag: Term, size: Term| {
        let guard = tuple(vec![atom_term("is_record"), atom_term("$1"), tag, size]);
        let clause = tuple(vec![
            atom_term("$1"),
            list(vec![guard]),
            list(vec![atom_term("$1")]),
        ]);
        let result = reg.select(&tid, &owner, &list(vec![clause])).unwrap();
        term_to_list_vec(&result)
    };

    // Non-atom Tag: runtime badarg -> guard-fail, select succeeds with [].
    let nonatom_tag = select_with_guard(&reg, int(42), int(3));
    assert!(nonatom_tag.is_empty(), "non-atom Tag must guard-fail");

    // Float Size: neither small int nor atom -> runtime badarg -> guard-fail.
    let float_size = select_with_guard(&reg, atom_term("foo"), Term::float(3.0));
    assert!(float_size.is_empty(), "float Size must guard-fail");
}

// ---------------------------------------------------------------------------
// Guard BIFs in BODY position (the DBIF_ALL lift).
//
// OTP: every guard_tab[] entry carries DBIF_ALL (erl_db_util.c lines
// 572-975; only the trace-control-word pseudo-BIFs at lines 958-975 are
// DBIF_TRACE_*-restricted); dmc_fun's context check (lines 5544-5552)
// admits any BIF with the DBIF_TABLE_BODY bit in body position, and the
// logical special forms compile context-free (line 5460). Type tests,
// comparisons, and logical operators are therefore legal select BODIES and
// return booleans per row. All expected values probed live on OTP 29.0.5.
// ---------------------------------------------------------------------------

/// Shared fixture for the body-lift oracle tests: a public ORDERED_SET
/// holding {foo,1,2}, {bar,1}, {baz} (key order bar < baz < foo, so the
/// per-row boolean lists are deterministic).
fn body_lift_table(reg: &mut EtsRegistry, owner: &ErlPid) -> Term {
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, owner, tuple(vec![atom_term("foo"), int(1), int(2)]))
        .unwrap();
    reg.insert(&tid, owner, tuple(vec![atom_term("bar"), int(1)]))
        .unwrap();
    reg.insert(&tid, owner, tuple(vec![atom_term("baz")]))
        .unwrap();
    tid
}

/// Run `ets:select(T, [{Head, Guards, [BodyExpr]}])` and return the rows.
fn select_body(
    reg: &EtsRegistry,
    tid: &Term,
    owner: &ErlPid,
    head: Term,
    guards: Vec<Term>,
    body_expr: Term,
) -> Vec<Term> {
    let clause = tuple(vec![head, list(guards), list(vec![body_expr])]);
    let result = reg.select(tid, owner, &list(vec![clause])).unwrap();
    term_to_list_vec(&result)
}

fn bools(v: &[&str]) -> Vec<Term> {
    v.iter().map(|s| atom_term(s)).collect()
}

#[test]
fn oracle_select_body_type_tests_return_booleans() {
    // OTP 29.0.5 (escript probe, rows in key order bar, baz, foo):
    //   [false,false,true] = ets:select(T, [{'$1',[],[{is_record,'$1',foo,3}]}]),
    //   [true,true,true]   = ets:select(T, [{'$1',[],[{is_atom,{element,1,'$1'}}]}]),
    //   [true]             = ets:select(T, [{{'_','$2','_'},[],[{is_integer,'$2'}]}]),
    //   [true,true,true]   = ets:select(T, [{'$1',[],[{is_tuple,'$1'}]}]),
    //   [false,false,false] = ets:select(T, [{'$1',[],[{is_list,'$1'}]}]).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = body_lift_table(&mut reg, &owner);

    let is_record_foo3 = tuple(vec![
        atom_term("is_record"),
        atom_term("$1"),
        atom_term("foo"),
        int(3),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], is_record_foo3),
        bools(&["false", "false", "true"])
    );

    let is_atom_elem1 = tuple(vec![
        atom_term("is_atom"),
        tuple(vec![atom_term("element"), int(1), atom_term("$1")]),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], is_atom_elem1),
        bools(&["true", "true", "true"])
    );

    let head3 = tuple(vec![atom_term("_"), atom_term("$2"), atom_term("_")]);
    let is_integer_v2 = tuple(vec![atom_term("is_integer"), atom_term("$2")]);
    assert_eq!(
        select_body(&reg, &tid, &owner, head3, vec![], is_integer_v2),
        bools(&["true"])
    );

    let is_tuple_v1 = tuple(vec![atom_term("is_tuple"), atom_term("$1")]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], is_tuple_v1),
        bools(&["true", "true", "true"])
    );

    let is_list_v1 = tuple(vec![atom_term("is_list"), atom_term("$1")]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], is_list_v1),
        bools(&["false", "false", "false"])
    );
}

#[test]
fn oracle_select_body_comparisons_return_booleans() {
    // OTP 29.0.5 (escript probe):
    //   [true]  = ets:select(T, [{{foo,'_','_'},[],[{'==',{element,1,'$_'},foo}]}]),
    //   [false,false,false] = ets:select(T, [{'$1',[],[{'=:=',1,1.0}]}]),
    //   [true,true,true]    = ets:select(T, [{'$1',[],[{'<',1,{element,1,'$1'}}]}]),
    //   [true]  = ets:select(T, [{{'_','$2','_'},[],[{'>=','$2',1}]}]).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = body_lift_table(&mut reg, &owner);

    let head_foo = tuple(vec![atom_term("foo"), atom_term("_"), atom_term("_")]);
    let eq_elem1_foo = tuple(vec![
        atom_term("=="),
        tuple(vec![atom_term("element"), int(1), atom_term("$_")]),
        atom_term("foo"),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, head_foo, vec![], eq_elem1_foo),
        bools(&["true"])
    );

    // Exact equality does not coerce: 1 =:= 1.0 is false on every row.
    let exact_int_float = tuple(vec![atom_term("=:="), int(1), Term::float(1.0)]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], exact_int_float),
        bools(&["false", "false", "false"])
    );

    // BEAM total term order: number < atom on every row's tag.
    let lt_cross_type = tuple(vec![
        atom_term("<"),
        int(1),
        tuple(vec![atom_term("element"), int(1), atom_term("$1")]),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], lt_cross_type),
        bools(&["true", "true", "true"])
    );

    let head3 = tuple(vec![atom_term("_"), atom_term("$2"), atom_term("_")]);
    let ge_v2_1 = tuple(vec![atom_term(">="), atom_term("$2"), int(1)]);
    assert_eq!(
        select_body(&reg, &tid, &owner, head3, vec![], ge_v2_1),
        bools(&["true"])
    );
}

#[test]
fn oracle_select_body_logical_forms_return_booleans() {
    // OTP 29.0.5 (escript probe, rows in key order bar, baz, foo):
    //   [true,true,true]   = [{'not',{is_atom,'$1'}}]
    //   [false,false,true] = [{'andalso',{is_tuple,'$1'},{is_record,'$1',foo,3}}]
    //   [false,true,true]  = [{'orelse',{is_record,'$1',foo,3},{is_record,'$1',baz,1}}]
    //   [true,false,true]  = [{'xor',{is_record,'$1',foo,3},{is_record,'$1',bar,2}}]
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = body_lift_table(&mut reg, &owner);

    let is_rec = |tag: &str, size: i64| {
        tuple(vec![
            atom_term("is_record"),
            atom_term("$1"),
            atom_term(tag),
            int(size),
        ])
    };

    let not_atom = tuple(vec![
        atom_term("not"),
        tuple(vec![atom_term("is_atom"), atom_term("$1")]),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], not_atom),
        bools(&["true", "true", "true"])
    );

    let andalso = tuple(vec![
        atom_term("andalso"),
        tuple(vec![atom_term("is_tuple"), atom_term("$1")]),
        is_rec("foo", 3),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], andalso),
        bools(&["false", "false", "true"])
    );

    let orelse = tuple(vec![
        atom_term("orelse"),
        is_rec("foo", 3),
        is_rec("baz", 1),
    ]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], orelse),
        bools(&["false", "true", "true"])
    );

    let xor = tuple(vec![atom_term("xor"), is_rec("foo", 3), is_rec("bar", 2)]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], xor),
        bools(&["true", "false", "true"])
    );
}

#[test]
fn oracle_select_body_value_bifs_unchanged() {
    // OTP 29.0.5 (escript probe, rows in key order bar, baz, foo):
    //   [bar,baz,foo] = [{element,1,'$1'}] body,
    //   [2,1,3]       = [{tuple_size,'$1'}] body,
    //   [2,1,3]       = [{size,'$1'}] body,
    //   [true,true,true] = guard [{'==',{is_tuple,'$1'},true}], body [true]
    //     (a boolean form is legal as a comparison OPERAND in guard position).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = body_lift_table(&mut reg, &owner);

    let elem1 = tuple(vec![atom_term("element"), int(1), atom_term("$1")]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], elem1),
        vec![atom_term("bar"), atom_term("baz"), atom_term("foo")]
    );

    let tuple_size = tuple(vec![atom_term("tuple_size"), atom_term("$1")]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], tuple_size),
        vec![int(2), int(1), int(3)]
    );

    let size = tuple(vec![atom_term("size"), atom_term("$1")]);
    assert_eq!(
        select_body(&reg, &tid, &owner, atom_term("$1"), vec![], size),
        vec![int(2), int(1), int(3)]
    );

    let guard = tuple(vec![
        atom_term("=="),
        tuple(vec![atom_term("is_tuple"), atom_term("$1")]),
        atom_term("true"),
    ]);
    assert_eq!(
        select_body(
            &reg,
            &tid,
            &owner,
            atom_term("$1"),
            vec![guard],
            atom_term("true")
        ),
        bools(&["true", "true", "true"])
    );
}

// ---------------------------------------------------------------------------
// Remaining guard_tab[] BIFs (the v0.6 guard-set completion chunk):
// is_integer/3 (range), is_bitstring/1, map_get/2, node/0, node/1, min/2,
// max/2, binary_part/2,3, and the self/0 special form.
//
// OTP sources: guard_tab[] (erl_db_util.c lines 572-757); is_integer_3
// (erl_bif_guard.c:337); min_2/max_2 (erl_bif_guard.c:475/481, CMP_GT/CMP_LT
// = arithmetic erts_cmp); node_0/node_1 (dist.c:6229/6218); map_get_2
// (erl_map.c:266); binary_part_2/3 (erl_bif_guard.c:455/460, erts_binary_part
// at erl_bif_binary.c:1954); self/0 dmc_self special form (matchSelf pushes
// self->common.id, erl_db_util.c:2747 -- the calling process in ets:select).
// Every expected value below was probed live on OTP 29.0.5 via
// ets:match_spec_run; the select path threads the caller pid as the match
// env, so self/0 and node/0 resolve to the owner here.
// ---------------------------------------------------------------------------

fn binary_term(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

#[test]
fn oracle_select_is_integer3_range_form() {
    // OTP 29.0.5:
    //   ets:select(T, [{{'$1'},[{is_integer,'$1',1,10}],['$1']}]) keeps 5,
    //   drops 0, 11, 5.0 (float X -> false), and a non-integer bound
    //   (is_integer,'$1',a,10) drops every row (badarg -> guard-fail).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    for v in [int(0), int(5), int(11), Term::float(5.0)] {
        reg.insert(&tid, &owner, tuple(vec![v])).unwrap();
    }

    let select_range = |lo: Term, hi: Term| {
        let guard = tuple(vec![atom_term("is_integer"), atom_term("$1"), lo, hi]);
        let clause = tuple(vec![
            tuple(vec![atom_term("$1")]),
            list(vec![guard]),
            list(vec![atom_term("$1")]),
        ]);
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause])).unwrap())
    };

    // 1..10 keeps only the integer 5.
    assert_eq!(select_range(int(1), int(10)), vec![int(5)]);
    // Inclusive bounds.
    assert_eq!(select_range(int(5), int(5)), vec![int(5)]);
    // Non-integer bound -> badarg -> every row guard-fails.
    assert!(select_range(atom_term("a"), int(10)).is_empty());
}

#[test]
fn oracle_select_is_bitstring_guard() {
    // OTP 29.0.5 (ordered_set, so the kept rows come out in BEAM term order):
    //   ets:select(T, [{{'$1'},[{is_bitstring,'$1'}],['$1']}]) = [<<>>, <<1,2>>]
    // -- keeps both binaries (incl <<>>), drops the atom and the list. An
    // ordered_set is used (not a set) so the multi-row result order is
    // deterministic; under term order <<>> sorts before <<1,2>>. (DREAM's
    // byte-granular Repr::Binary agrees with is_binary on every term DREAM can
    // build; the sub-byte-bitstring split is deferred.)
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    for v in [
        binary_term(&[1, 2]),
        binary_term(&[]),
        atom_term("a"),
        list(vec![int(1)]),
    ] {
        reg.insert(&tid, &owner, tuple(vec![v])).unwrap();
    }
    let guard = tuple(vec![atom_term("is_bitstring"), atom_term("$1")]);
    let clause = tuple(vec![
        tuple(vec![atom_term("$1")]),
        list(vec![guard]),
        list(vec![atom_term("$1")]),
    ]);
    let kept = term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause])).unwrap());
    assert_eq!(kept, vec![binary_term(&[]), binary_term(&[1, 2])]);
}

#[test]
fn oracle_select_map_get_present_and_guard_fail() {
    // OTP 29.0.5:
    //   body [{map_get,k,'$1'}] over {#{k=>42}} -> [42];
    //   guard [{'==',{map_get,nope,'$1'},42}] over the same row -> [] (badkey
    //     -> guard-fail);
    //   guard [{'==',{map_get,k,'$1'},42}] -> [ok] (present).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let m = Term::map_from_pairs(vec![(atom_term("k"), int(42))]);
    reg.insert(&tid, &owner, tuple(vec![m])).unwrap();

    // body map_get present -> [42].
    let body = tuple(vec![atom_term("map_get"), atom_term("k"), atom_term("$1")]);
    let body_clause = tuple(vec![
        tuple(vec![atom_term("$1")]),
        list(vec![]),
        list(vec![body]),
    ]);
    assert_eq!(
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![body_clause])).unwrap()),
        vec![int(42)]
    );

    // guard with present key -> [ok]; missing key -> [].
    let guarded = |key: &str| {
        let guard = tuple(vec![
            atom_term("=="),
            tuple(vec![atom_term("map_get"), atom_term(key), atom_term("$1")]),
            int(42),
        ]);
        let clause = tuple(vec![
            tuple(vec![atom_term("$1")]),
            list(vec![guard]),
            list(vec![atom_term("ok")]),
        ]);
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause])).unwrap())
    };
    assert_eq!(guarded("k"), vec![atom_term("ok")]);
    assert!(guarded("nope").is_empty());
}

#[test]
fn oracle_select_node_self_and_node_of_pid() {
    // OTP 29.0.5: body [{node}] returns the local node; [{node,'$1'}] over a
    // pid returns that pid's node; in DREAM the select caller is the owner, so
    // node/0 resolves to nonode@nohost (the owner pid's node).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    // Store a pid so node/1 has a node container to read.
    let stored_pid = Term::pid(make_pid(7));
    reg.insert(&tid, &owner, tuple(vec![stored_pid.clone()]))
        .unwrap();

    // node/0 -> the local node (owner's node = nonode@nohost).
    let node0 = tuple(vec![atom_term("node")]);
    let clause0 = tuple(vec![
        tuple(vec![atom_term("$1")]),
        list(vec![]),
        list(vec![node0]),
    ]);
    assert_eq!(
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause0])).unwrap()),
        vec![atom_term("nonode@nohost")]
    );

    // node/1 -> the stored pid's node.
    let node1 = tuple(vec![atom_term("node"), atom_term("$1")]);
    let clause1 = tuple(vec![
        tuple(vec![atom_term("$1")]),
        list(vec![]),
        list(vec![node1]),
    ]);
    assert_eq!(
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause1])).unwrap()),
        vec![atom_term("nonode@nohost")]
    );
}

#[test]
fn oracle_select_self_returns_caller_pid() {
    // OTP 29.0.5: body [{self}] returns the calling process's pid; a guard
    // [{'==','$1',{self}}] filters to the row equal to the caller. In DREAM's
    // select the caller is the owner, so {self} == owner's pid term.
    let mut reg = new_registry();
    let owner = make_pid(3);
    let owner_pid_term = Term::pid(owner.clone());
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    // Two rows: one holding the owner's pid, one holding a different pid.
    reg.insert(&tid, &owner, tuple(vec![owner_pid_term.clone()]))
        .unwrap();
    let other_pid_term = Term::pid(make_pid(99));
    reg.insert(&tid, &owner, tuple(vec![other_pid_term]))
        .unwrap();

    // body {self} -> the owner pid, once per row.
    let body = tuple(vec![atom_term("self")]);
    let body_clause = tuple(vec![
        tuple(vec![atom_term("$1")]),
        list(vec![]),
        list(vec![body]),
    ]);
    let selves = term_to_list_vec(&reg.select(&tid, &owner, &list(vec![body_clause])).unwrap());
    assert_eq!(selves, vec![owner_pid_term.clone(), owner_pid_term.clone()]);

    // guard {'==', '$1', {self}} -> only the row holding the owner's pid.
    let guard = tuple(vec![
        atom_term("=="),
        atom_term("$1"),
        tuple(vec![atom_term("self")]),
    ]);
    let guard_clause = tuple(vec![
        tuple(vec![atom_term("$1")]),
        list(vec![guard]),
        list(vec![atom_term("$1")]),
    ]);
    assert_eq!(
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![guard_clause])).unwrap()),
        vec![owner_pid_term]
    );
}

#[test]
fn oracle_select_min_max_arithmetic_order() {
    // OTP 29.0.5: min/max use CMP_GT/CMP_LT (arithmetic erts_cmp), so on a
    // mixed int/float TIE the FIRST argument wins:
    //   min(3,5)=3, max(3,5)=5, min(a,1)=1, max(a,1)=a,
    //   min(1,1.0)=1, min(1.0,1)=1.0, max(1,1.0)=1.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    // single ordered_set-free set row; we vary the spec, not the data.
    reg.insert(&tid, &owner, tuple(vec![atom_term("x")]))
        .unwrap();

    let apply2 = |op: &str, a: Term, b: Term| {
        // Operands are runtime values wrapped in `{const, V}` so an atom like
        // `a` is treated as a literal, not a call/variable.
        let body = tuple(vec![atom_term(op), lit(a), lit(b)]);
        let clause = tuple(vec![
            tuple(vec![atom_term("$1")]),
            list(vec![]),
            list(vec![body]),
        ]);
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause])).unwrap())
    };

    assert_eq!(apply2("min", int(3), int(5)), vec![int(3)]);
    assert_eq!(apply2("max", int(3), int(5)), vec![int(5)]);
    assert_eq!(apply2("min", atom_term("a"), int(1)), vec![int(1)]);
    assert_eq!(apply2("max", atom_term("a"), int(1)), vec![atom_term("a")]);
    // Tie: first arg wins.
    assert_eq!(apply2("min", int(1), Term::float(1.0)), vec![int(1)]);
    assert_eq!(
        apply2("min", Term::float(1.0), int(1)),
        vec![Term::float(1.0)]
    );
    assert_eq!(apply2("max", int(1), Term::float(1.0)), vec![int(1)]);
}

/// Wrap a runtime value as a `{const, V}` so it is treated as a literal in
/// expression position (an atom/tuple would otherwise be a call/constructor).
fn lit(v: Term) -> Term {
    tuple(vec![atom_term("const"), v])
}

#[test]
fn oracle_select_binary_part_2_and_3() {
    // OTP 29.0.5:
    //   binary_part(<<1,2,3,4>>,1,2)=<<2,3>>;
    //   binary_part(<<1,2,3,4>>,3,-2)=<<2,3>> (negative len counts backward);
    //   binary_part(<<1,2,3,4>>,{1,2})=<<2,3>> (the /2 PosLen-tuple form);
    //   an out-of-bounds range raises badarg -> guard-fail (empty result).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![binary_term(&[1, 2, 3, 4])]))
        .unwrap();

    let run_body = |body: Term| {
        let clause = tuple(vec![
            tuple(vec![atom_term("$1")]),
            list(vec![]),
            list(vec![body]),
        ]);
        term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause])).unwrap())
    };

    // /3 forward.
    let bp3 = tuple(vec![
        atom_term("binary_part"),
        atom_term("$1"),
        int(1),
        int(2),
    ]);
    assert_eq!(run_body(bp3), vec![binary_term(&[2, 3])]);

    // /3 backward (negative len).
    let bp3_back = tuple(vec![
        atom_term("binary_part"),
        atom_term("$1"),
        int(3),
        int(-2),
    ]);
    assert_eq!(run_body(bp3_back), vec![binary_term(&[2, 3])]);

    // /2 with the {{1,2}} PosLen constructor tuple.
    let bp2 = tuple(vec![
        atom_term("binary_part"),
        atom_term("$1"),
        tuple(vec![tuple(vec![int(1), int(2)])]),
    ]);
    assert_eq!(run_body(bp2), vec![binary_term(&[2, 3])]);

    // OOB -> matchCatch substitutes 'EXIT' per OTP body do_catch semantics.
    // OTP 29.0.5 probe: body [{binary_part,'$1',1,99}] over {<<1,2,3,4>>} ->
    // ['EXIT']. Under guard-fail semantics the row would be excluded; under
    // body do_catch the row is kept with 'EXIT' as the result.
    let bp3_oob = tuple(vec![
        atom_term("binary_part"),
        atom_term("$1"),
        int(1),
        int(99),
    ]);
    assert_eq!(run_body(bp3_oob), vec![atom_term("EXIT")]);
}

// ---------------------------------------------------------------------------
// Match-spec truth semantics: matchTrue exactness, strict and/or, expression
// operands, andalso/orelse short-circuit + last-operand passthrough.
//
// OTP sources: matchTrue requires exactly am_true (erl_db_util.c:2675-2678);
// matchAnd/matchOr pop ALL operands and FAIL on any non-boolean (2679-2714);
// matchAndAlso/matchOrElse short-circuit on exact booleans and let the last
// operand's value flow through (2715-2742); dmc_and/dmc_or/dmc_andalso/
// dmc_orelse accept 1+ operands and compile every operand with dmc_expr
// (4701-4860); not/xor are the strict-boolean BIFs not_1/xor_2 (lines
// 946-957). All expected values probed live on OTP 29.0.5.
// ---------------------------------------------------------------------------

/// Shared fixture for the truth-semantics oracle tests: a public ordered_set
/// holding {k1,true}, {k2,false}, {k3,5}, {k4,[1,2]} (key order k1 < k2 <
/// k3 < k4, so the value column reads [true, false, 5, [1,2]]).
fn truth_semantics_table(reg: &mut EtsRegistry, owner: &ErlPid) -> Term {
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, owner, tuple(vec![atom_term("k1"), atom_term("true")]))
        .unwrap();
    reg.insert(
        &tid,
        owner,
        tuple(vec![atom_term("k2"), atom_term("false")]),
    )
    .unwrap();
    reg.insert(&tid, owner, tuple(vec![atom_term("k3"), int(5)]))
        .unwrap();
    reg.insert(
        &tid,
        owner,
        tuple(vec![atom_term("k4"), list(vec![int(1), int(2)])]),
    )
    .unwrap();
    tid
}

/// Run `ets:select(T, [{{'$1','$2'}, Guards, ['$2']}])` and return the rows.
fn select_values_with_guards(
    reg: &EtsRegistry,
    tid: &Term,
    owner: &ErlPid,
    guards: Vec<Term>,
) -> Vec<Term> {
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let clause = tuple(vec![head, list(guards), list(vec![atom_term("$2")])]);
    let result = reg.select(tid, owner, &list(vec![clause])).unwrap();
    term_to_list_vec(&result)
}

/// The value column in key order: [true, false, 5, [1,2]].
fn all_truth_values() -> Vec<Term> {
    vec![
        atom_term("true"),
        atom_term("false"),
        int(5),
        list(vec![int(1), int(2)]),
    ]
}

#[test]
fn oracle_select_guard_element_requires_exactly_true() {
    // OTP 29.0.5 (escript probe):
    //   [] = guard [{'+',1,1}]            -- 2 is not 'true': matchTrue FAILs
    //   [true,false,5,[1,2]] = guard [true]
    //   [] = guard [5]
    //   [true] = guard ['$2']             -- only the row whose value is 'true'
    //   [true,false,5,[1,2]] = guard [{hd,{const,[true]}}]
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);

    let arith = tuple(vec![atom_term("+"), int(1), int(1)]);
    assert!(
        select_values_with_guards(&reg, &tid, &owner, vec![arith]).is_empty(),
        "a guard evaluating to 2 must select nothing (matchTrue is exact)"
    );

    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![atom_term("true")]),
        all_truth_values()
    );
    assert!(select_values_with_guards(&reg, &tid, &owner, vec![int(5)]).is_empty());
    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![atom_term("$2")]),
        vec![atom_term("true")]
    );

    let hd_true = tuple(vec![
        atom_term("hd"),
        tuple(vec![atom_term("const"), list(vec![atom_term("true")])]),
    ]);
    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![hd_true]),
        all_truth_values()
    );
}

#[test]
fn oracle_select_guard_not_operand_is_expression_strict_boolean() {
    // OTP 29.0.5: [false] = guard [{'not','$2'}] -- compiles (the operand is
    // an expression), and not_1 selects only the row whose value is 'false'.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);

    let not_var = tuple(vec![atom_term("not"), atom_term("$2")]);
    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![not_var]),
        vec![atom_term("false")]
    );
}

#[test]
fn oracle_select_guard_and_or_evaluate_all_operands() {
    // OTP 29.0.5: and/or evaluate ALL operands; ANY non-boolean FAILs the
    // guard even when another operand already decided the result:
    //   [] = guard [{'and',true,5}]
    //   [] = guard [{'and',false,5}]
    //   [] = guard [{'or',true,5}]
    //   [] = select with guard [{'or',{is_tuple,'$1'},{hd,'$1'}}]  (head '$1')
    //   [true] = guard [{'and','$2',true}]
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);

    for guard in [
        tuple(vec![atom_term("and"), atom_term("true"), int(5)]),
        tuple(vec![atom_term("and"), atom_term("false"), int(5)]),
        tuple(vec![atom_term("or"), atom_term("true"), int(5)]),
    ] {
        assert!(
            select_values_with_guards(&reg, &tid, &owner, vec![guard.clone()]).is_empty(),
            "guard {guard:?} must FAIL on the non-boolean operand"
        );
    }

    // The headline divergence probe: is_tuple('$1') is true on every row,
    // but hd('$1') of a non-list FAILs the whole guard -- no short-circuit.
    let or_hd = tuple(vec![
        atom_term("or"),
        tuple(vec![atom_term("is_tuple"), atom_term("$1")]),
        tuple(vec![atom_term("hd"), atom_term("$1")]),
    ]);
    let clause = tuple(vec![
        atom_term("$1"),
        list(vec![or_hd]),
        list(vec![atom_term("$1")]),
    ]);
    let result = reg.select(&tid, &owner, &list(vec![clause])).unwrap();
    assert_eq!(result, nil(), "strict 'or' must not short-circuit past hd");

    let and_var = tuple(vec![atom_term("and"), atom_term("$2"), atom_term("true")]);
    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![and_var]),
        vec![atom_term("true")]
    );
}

#[test]
fn oracle_select_guard_and_or_are_variadic() {
    // OTP 29.0.5: dmc_and/dmc_or accept 1+ operands; zero operands is badarg:
    //   all rows = guard [{'and',true,true,true}] / [{'and',true}] /
    //              [{'or',false,false,true}]
    //   {'EXIT',{badarg,_}} = guard [{'and'}]
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);

    for guard in [
        tuple(vec![
            atom_term("and"),
            atom_term("true"),
            atom_term("true"),
            atom_term("true"),
        ]),
        tuple(vec![atom_term("and"), atom_term("true")]),
        tuple(vec![
            atom_term("or"),
            atom_term("false"),
            atom_term("false"),
            atom_term("true"),
        ]),
    ] {
        assert_eq!(
            select_values_with_guards(&reg, &tid, &owner, vec![guard.clone()]),
            all_truth_values(),
            "variadic guard {guard:?} must select all rows"
        );
    }

    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let clause = tuple(vec![
        head,
        list(vec![tuple(vec![atom_term("and")])]),
        list(vec![atom_term("$2")]),
    ]);
    assert!(
        reg.select(&tid, &owner, &list(vec![clause])).is_err(),
        "zero-operand 'and' must be badarg at compile"
    );
}

#[test]
fn oracle_select_guard_andalso_orelse_short_circuit_strict_nonlast() {
    // OTP 29.0.5: andalso/orelse DO short-circuit (contrast strict and/or);
    // non-last operands must be exactly boolean; the last operand's value
    // flows through and matchTrue requires exactly 'true':
    //   [] = guard [{'andalso',false,{hd,'$2'}}]    (short-circuit, no FAIL)
    //   all rows = guard [{'orelse',true,{hd,'$2'}}]
    //   [] = guard [{'andalso',5,true}]             (non-last must be bool)
    //   [] = guard [{'andalso',true,5}]             (passthrough 5 != 'true')
    //   [] = guard [{'andthen',true,5}]             (andalso synonym)
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);

    let hd_var = tuple(vec![atom_term("hd"), atom_term("$2")]);
    let andalso_sc = tuple(vec![
        atom_term("andalso"),
        atom_term("false"),
        hd_var.clone(),
    ]);
    assert!(select_values_with_guards(&reg, &tid, &owner, vec![andalso_sc]).is_empty());

    let orelse_sc = tuple(vec![atom_term("orelse"), atom_term("true"), hd_var]);
    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![orelse_sc]),
        all_truth_values(),
        "orelse must short-circuit past the failing hd"
    );

    for guard in [
        tuple(vec![atom_term("andalso"), int(5), atom_term("true")]),
        tuple(vec![atom_term("andalso"), atom_term("true"), int(5)]),
        tuple(vec![atom_term("andthen"), atom_term("true"), int(5)]),
    ] {
        assert!(
            select_values_with_guards(&reg, &tid, &owner, vec![guard.clone()]).is_empty(),
            "guard {guard:?} must select nothing"
        );
    }
}

#[test]
fn oracle_select_body_andalso_orelse_last_operand_passthrough() {
    // OTP 29.0.5 (body position, 4 rows):
    //   [5,5,5,5]     = [{'andalso',true,5}]   -- last operand value through
    //   [5,5,5,5]     = [{'orelse',false,5}]
    //   [false x4]    = [{'andalso',false,5}]  -- short-circuit value
    //   [true x4]     = [{'orelse',true,5}]
    //   [42,42,42,42] = [{'andalso',true,true,42}]  -- variadic
    //   [false x4]    = [{'orelse',false}]     -- single operand
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let four = |t: Term| vec![t.clone(), t.clone(), t.clone(), t];

    let cases = [
        (
            tuple(vec![atom_term("andalso"), atom_term("true"), int(5)]),
            four(int(5)),
        ),
        (
            tuple(vec![atom_term("orelse"), atom_term("false"), int(5)]),
            four(int(5)),
        ),
        (
            tuple(vec![atom_term("andalso"), atom_term("false"), int(5)]),
            four(atom_term("false")),
        ),
        (
            tuple(vec![atom_term("orelse"), atom_term("true"), int(5)]),
            four(atom_term("true")),
        ),
        (
            tuple(vec![
                atom_term("andalso"),
                atom_term("true"),
                atom_term("true"),
                int(42),
            ]),
            four(int(42)),
        ),
        (
            tuple(vec![atom_term("orelse"), atom_term("false")]),
            four(atom_term("false")),
        ),
    ];
    for (body, expected) in cases {
        assert_eq!(
            select_body(&reg, &tid, &owner, head.clone(), vec![], body.clone()),
            expected,
            "body {body:?} must pass the deciding value through"
        );
    }
}

#[test]
fn oracle_select_guard_xor_strict_boolean_arity_2() {
    // OTP 29.0.5: xor_2 is a plain arity-2 BIF -- a non-boolean operand is
    // guard-fail, three operands is compile badarg:
    //   [false] = guard [{'xor','$2',true}]
    //   {'EXIT',{badarg,_}} = guard [{'xor',true,false,false}]
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = truth_semantics_table(&mut reg, &owner);

    let xor_var = tuple(vec![atom_term("xor"), atom_term("$2"), atom_term("true")]);
    assert_eq!(
        select_values_with_guards(&reg, &tid, &owner, vec![xor_var]),
        vec![atom_term("false")]
    );

    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let xor3 = tuple(vec![
        atom_term("xor"),
        atom_term("true"),
        atom_term("false"),
        atom_term("false"),
    ]);
    let clause = tuple(vec![head, list(vec![xor3]), list(vec![atom_term("$2")])]);
    assert!(
        reg.select(&tid, &owner, &list(vec![clause])).is_err(),
        "xor/3 must be badarg at compile"
    );
}

#[test]
fn oracle_match_returns_bindings() {
    // OTP: [[mval]] = ets:match(T, {mkey, '$1'}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("mkey"), atom_term("mval")]),
    )
    .unwrap();
    let pattern = tuple(vec![atom_term("mkey"), atom_term("$1")]);
    let result = reg.match_pattern(&tid, &owner, &pattern).unwrap();
    let outer = term_to_list_vec(&result);
    assert_eq!(outer.len(), 1);
    let inner = term_to_list_vec(&outer[0]);
    assert!(inner.contains(&atom_term("mval")));
}

#[test]
fn oracle_delete_object_removes_specific_object() {
    // OTP: [{dk, 2}] = ets:lookup(T, dk) after delete_object({dk, 1}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Bag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let obj1 = tuple(vec![atom_term("dk"), int(1)]);
    let obj2 = tuple(vec![atom_term("dk"), int(2)]);
    reg.insert(&tid, &owner, obj1.clone()).unwrap();
    reg.insert(&tid, &owner, obj2.clone()).unwrap();
    reg.delete_object(&tid, &owner, obj1.clone()).unwrap();
    let result = reg.lookup(&tid, &owner, atom_term("dk")).unwrap();
    let objs = term_to_list_vec(&result);
    assert!(!objs.contains(&obj1));
    assert!(objs.contains(&obj2));
}

#[test]
fn oracle_delete_table_by_owner_returns_true() {
    // OTP: true = ets:delete(T) when called by the owner.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.delete(&tid, &owner).unwrap();
    assert_eq!(result, atom_term("true"));
    assert!(
        reg.get_by_id(id).is_none(),
        "table must be gone after delete"
    );
}

#[test]
fn oracle_delete_no_such_table_raises_badarg() {
    // OTP: ets:delete(9999999) raises error:badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let bad_tid = Term::int(9_999_999);
    let result = reg.delete(&bad_tid, &owner);
    // NoSuchTable maps to error:badarg at the BIF shim layer.
    assert_eq!(result, Err(EtsError::NoSuchTable));
}

#[test]
fn oracle_bag_deduplicates_identical_objects() {
    // OTP: [{1,a}] = ets:lookup(T,1) after inserting {1,a} twice into a bag.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Bag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("b"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let obj = tuple(vec![int(1), atom_term("a")]);
    reg.insert(&tid, &owner, obj.clone()).unwrap();
    reg.insert(&tid, &owner, obj.clone()).unwrap(); // duplicate
    let result = reg.lookup(&tid, &owner, int(1)).unwrap();
    let objs = term_to_list_vec(&result);
    assert_eq!(objs.len(), 1, "bag must deduplicate identical objects");
    assert_eq!(objs[0], obj);
}

#[test]
fn oracle_insert_non_tuple_raises_badarg() {
    // OTP: ets:insert(T, oops) raises error:badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let non_tuple = atom_term("oops");
    let result = reg.insert(&tid, &owner, non_tuple);
    // Registry receives an atom (neither a tuple nor a list): BadArg.
    // At the BIF shim layer this maps to error:badarg.
    assert!(result.is_err(), "inserting a non-tuple must fail");
}

#[test]
fn oracle_give_away_transfer_message_shape() {
    // OTP: give_away/3 sends {'ETS-TRANSFER', Tid, FromPid, Data} to new owner.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let new_owner = make_pid(2);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = reg.tid_term_for(id).unwrap();
    let msg = reg
        .give_away(&tid, &owner, new_owner.clone(), atom_term("gift_data"))
        .unwrap();
    // Message must be a 4-tuple {'ETS-TRANSFER', Tid, FromPid, Data}.
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("give_away message must be a tuple");
    };
    assert_eq!(elems.len(), 4, "ETS-TRANSFER must be a 4-tuple");
    // First element: 'ETS-TRANSFER' atom.
    let ReprView::Atom(tag) = elems[0].view() else {
        panic!("first element must be atom");
    };
    assert_eq!(tag.atom().as_str(), "ETS-TRANSFER");
    // Second element: the table's reference tid (N5), not an integer.
    assert!(
        matches!(elems[1].view(), ReprView::Ref(_)),
        "ETS-TRANSFER Tid must be a reference (N5), got {:?}",
        elems[1]
    );
    assert_eq!(elems[1], tid, "ETS-TRANSFER Tid must be the table's tid");
    // Fourth element: gift_data.
    let ReprView::Atom(data) = elems[3].view() else {
        panic!("fourth element must be atom");
    };
    assert_eq!(data.atom().as_str(), "gift_data");
}

// ---------------------------------------------------------------------------
// v0.4 BIFs: lookup_element/4, update_element/3, update_counter/3-4,
//            foldl/3, foldr/3
// ---------------------------------------------------------------------------

// Minimal BifProcess for fold oracle tests.
//
// Implements a summation fold: extracts the second element of the object
// tuple, adds it to the running i64 accumulator stored in Repr::Int.
struct SumFoldProcess;

impl BifProcess for SumFoldProcess {
    type Ctx<'a> = ();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, _exc: dreamvm_error::Exception) {}
    fn charge_reductions(&mut self, _cost: u32) {}
    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        args: &[Term],
        _ctx: Option<&mut ()>,
    ) -> Result<Term, dreamvm_error::Exception> {
        // args[0] = {Key, Value}; args[1] = Acc (Int).
        let val = match args[0].view() {
            ReprView::Tuple(elems) => match elems.get(1) {
                Some(t) => match t.view() {
                    ReprView::Int(n) => n,
                    _ => 0,
                },
                None => 0,
            },
            _ => 0,
        };
        let acc = match args[1].view() {
            ReprView::Int(n) => n,
            _ => 0,
        };
        Ok(Term::int(acc + val))
    }
}

#[test]
fn oracle_lookup_element_4_returns_default_on_missing_key() {
    // OTP: ets:lookup_element(T, 99, 1, fallback) = fallback when 99 absent.
    // Source: erts/emulator/beam/erl_db.c::ets_lookup_element_4 (line 2972);
    // DB_ERROR_BADKEY branch returns Default.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg
        .lookup_element_default(&tid, &owner, int(99), 1, atom_term("fallback"))
        .unwrap();
    assert_eq!(result, atom_term("fallback"));
}

#[test]
fn oracle_lookup_element_4_returns_element_when_key_found() {
    // OTP: ets:lookup_element(T, 1, 2, fallback) = hello after insert({1, hello}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("hello")]))
        .unwrap();
    let result = reg
        .lookup_element_default(&tid, &owner, int(1), 2, atom_term("fallback"))
        .unwrap();
    assert_eq!(result, atom_term("hello"));
}

#[test]
fn oracle_update_element_returns_true_on_existing_key() {
    // OTP: ets:update_element(T, 1, {2, new}) = true when key exists.
    // Source: erl_db.c::do_update_element DB_ERROR_NONE -> BIF_RET(am_true).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![int(1), atom_term("old"), atom_term("extra")]),
    )
    .unwrap();
    let pv = tuple(vec![int(2), atom_term("new")]);
    let result = reg.update_element(&tid, &owner, int(1), &pv).unwrap();
    assert_eq!(result, atom_term("true"));
    let lookup = reg.lookup(&tid, &owner, int(1)).unwrap();
    let objs = term_to_list_vec(&lookup);
    assert_eq!(
        objs,
        vec![tuple(vec![int(1), atom_term("new"), atom_term("extra")])]
    );
}

#[test]
fn oracle_update_element_returns_false_on_missing_key() {
    // OTP: ets:update_element(T, 99, {2, new}) = false when key absent.
    // Source: erl_db.c::do_update_element DB_ERROR_BADKEY -> BIF_RET(am_false).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let pv = tuple(vec![int(2), atom_term("new")]);
    let result = reg.update_element(&tid, &owner, int(99), &pv).unwrap();
    assert_eq!(result, atom_term("false"));
}

#[test]
fn oracle_update_element_list_form_updates_multiple_fields() {
    // OTP: [{key, 77, 88}] after [{2,77},{3,88}] update.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(10), int(20)]))
        .unwrap();
    let pv_list = list(vec![
        tuple(vec![int(2), int(77)]),
        tuple(vec![int(3), int(88)]),
    ]);
    let result = reg.update_element(&tid, &owner, int(1), &pv_list).unwrap();
    assert_eq!(result, atom_term("true"));
    let lookup = reg.lookup(&tid, &owner, int(1)).unwrap();
    let objs = term_to_list_vec(&lookup);
    assert_eq!(objs, vec![tuple(vec![int(1), int(77), int(88)])]);
}

#[test]
fn oracle_update_element_bag_raises_badarg() {
    // OTP: ets:update_element on a bag table raises error:badarg.
    // Source: erl_db.c::do_update_element "!(DB_SET|DB_ORDERED_SET)" check.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Bag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let pv = tuple(vec![int(2), int(99)]);
    let result = reg.update_element(&tid, &owner, int(1), &pv);
    assert!(result.is_err(), "update_element on bag must fail");
}

#[test]
fn oracle_update_counter_plain_incr_increments_counter() {
    // OTP: 5 = ets:update_counter(T, 1, 5) after insert({1, 0}).
    // Source: erl_db.c::do_update_counter plain integer form (line ~1526).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(0)]))
        .unwrap();
    let result = reg
        .update_counter(&tid, &owner, int(1), &int(5), None)
        .unwrap();
    assert_eq!(result, int(5));
    let stored = reg.lookup(&tid, &owner, int(1)).unwrap();
    let objs = term_to_list_vec(&stored);
    assert_eq!(objs, vec![tuple(vec![int(1), int(5)])]);
}

#[test]
fn oracle_update_counter_tuple_op_increments_specified_field() {
    // OTP: 90 = ets:update_counter(T, key, {2, -10}) after insert({key, 100}).
    // Source: erl_db.c::do_update_counter {Pos, Incr} tuple branch.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![atom_term("key"), int(100)]))
        .unwrap();
    let op = tuple(vec![int(2), int(-10)]);
    let result = reg
        .update_counter(&tid, &owner, atom_term("key"), &op, None)
        .unwrap();
    assert_eq!(result, int(90));
}

#[test]
fn oracle_update_counter_warp_wraps_when_threshold_exceeded() {
    // OTP: 0 = ets:update_counter(T, 1, {2, 5, 10, 0}) after insert({1, 8}).
    // 8 + 5 = 13 > 10, so wraps to 0.
    // Source: erl_db.c::do_update_counter warp logic (line ~1630).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(8)]))
        .unwrap();
    let op = tuple(vec![int(2), int(5), int(10), int(0)]);
    let result = reg.update_counter(&tid, &owner, int(1), &op, None).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn oracle_update_counter_missing_key_raises_badarg() {
    // OTP: ets:update_counter(T, missing, 1) raises error:badarg.
    // Source: erl_db.c::do_update_counter DB_ERROR_BADPARAM on missing key.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.update_counter(&tid, &owner, int(99), &int(1), None);
    assert!(result.is_err(), "update_counter on missing key must fail");
}

#[test]
fn oracle_update_counter_4_inserts_default_on_missing_key() {
    // OTP: 3 = ets:update_counter(T, 42, 3, {42, 0}); [{42,3}] = ets:lookup(T,42).
    // Source: ets_update_counter_4 (line 1715) inserts default then increments.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let default_obj = tuple(vec![int(42), int(0)]);
    let result = reg
        .update_counter(&tid, &owner, int(42), &int(3), Some(default_obj))
        .unwrap();
    assert_eq!(result, int(3));
    let stored = reg.lookup(&tid, &owner, int(42)).unwrap();
    let objs = term_to_list_vec(&stored);
    assert_eq!(objs, vec![tuple(vec![int(42), int(3)])]);
}

#[test]
fn oracle_update_counter_4_default_key_element_overridden_with_lookup_key() {
    // OTP overrides the default object's key element with the lookup Key
    // before inserting it. The default tuple's own key-element value is
    // irrelevant -- it is replaced by `key` at `keypos`.
    //
    // OTP 29.0.5:
    //   T = ets:new(t, [set]),
    //   1 = ets:update_counter(T, k, {2, 1}, {other, 0}),
    //   [{k, 1}] = ets:tab2list(T).   %% NOT {other, 1}
    //
    // Source: erl_db_hash.c::db_lookup_dbterm_hash -- `htop[keypos] = key`
    // in the `obj != THE_NON_VALUE` (default-insert) branch.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Default object has key element `other`, but we look up `k`.
    let op = tuple(vec![int(2), int(1)]);
    let default_obj = tuple(vec![atom_term("other"), int(0)]);
    let result = reg
        .update_counter(&tid, &owner, atom_term("k"), &op, Some(default_obj))
        .unwrap();
    assert_eq!(
        result,
        int(1),
        "default inserted as {{k,0}} then incremented"
    );

    // The stored object is keyed by `k`, not `other`.
    let by_k = reg.lookup(&tid, &owner, atom_term("k")).unwrap();
    assert_eq!(
        term_to_list_vec(&by_k),
        vec![tuple(vec![atom_term("k"), int(1)])],
        "key element overridden with lookup key"
    );
    let by_other = reg.lookup(&tid, &owner, atom_term("other")).unwrap();
    assert!(
        matches!(by_other.view(), ReprView::Nil),
        "no object keyed by the default's own key element"
    );
}

#[test]
fn oracle_update_counter_4_default_with_custom_keypos_overridden() {
    // Same override under a non-default keypos.
    //
    // OTP 29.0.5:
    //   T = ets:new(t, [set, {keypos, 2}]),
    //   1 = ets:update_counter(T, k, {3, 1}, {val, placeholder, 0}),
    //   [{val, k, 1}] = ets:tab2list(T).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Set,
        access: AccessMode::Public,
        keypos: 2,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();

    let op = tuple(vec![int(3), int(1)]);
    let default_obj = tuple(vec![atom_term("val"), atom_term("placeholder"), int(0)]);
    let result = reg
        .update_counter(&tid, &owner, atom_term("k"), &op, Some(default_obj))
        .unwrap();
    assert_eq!(result, int(1));

    let by_k = reg.lookup(&tid, &owner, atom_term("k")).unwrap();
    assert_eq!(
        term_to_list_vec(&by_k),
        vec![tuple(vec![atom_term("val"), atom_term("k"), int(1)])],
        "keypos-2 key element overridden with lookup key"
    );
}

#[test]
fn oracle_update_counter_4_default_shorter_than_keypos_is_badarg() {
    // A default tuple too short to hold the key at `keypos` is badarg, matching
    // OTP's assertion that `arity >= keypos` for the default object.
    //
    // OTP 29.0.5:
    //   T = ets:new(t, [set, {keypos, 2}]),
    //   {error, badarg} = (catch ets:update_counter(T, k, {3,1}, {onlyone})).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::Set,
        access: AccessMode::Public,
        keypos: 2,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();

    let op = tuple(vec![int(3), int(1)]);
    let default_obj = tuple(vec![atom_term("onlyone")]);
    let result = reg.update_counter(&tid, &owner, atom_term("k"), &op, Some(default_obj));
    assert!(
        result.is_err(),
        "default tuple shorter than keypos must be badarg"
    );
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn oracle_foldl_sums_values() {
    // OTP: 60 = ets:foldl(fun({_,V},Acc) -> Acc+V end, 0, T)
    //           after inserting {1,10},{2,20},{3,30}.
    // Source: lib/stdlib/src/ets.erl::foldl/3 (line 2487).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(2), int(20)]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(3), int(30)]))
        .unwrap();
    let mut proc = SumFoldProcess;
    let fun_term = nil();
    let bif_return = reg
        .foldl(&mut proc, None, &tid, &owner, &fun_term, int(0))
        .unwrap();
    let result = match bif_return {
        NativeOutcome::Return(t) => t,
        other => panic!("expected NativeOutcome::Return, got {:?}", other),
    };
    assert_eq!(result, int(60));
}

#[test]
fn oracle_foldl_empty_table_returns_acc0() {
    // OTP: seed = ets:foldl(fun(_, A) -> A end, seed, T) on empty table.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let mut proc = SumFoldProcess;
    let bif_return = reg
        .foldl(&mut proc, None, &tid, &owner, &nil(), atom_term("seed"))
        .unwrap();
    let result = match bif_return {
        NativeOutcome::Return(t) => t,
        other => panic!("expected NativeOutcome::Return, got {:?}", other),
    };
    assert_eq!(result, atom_term("seed"));
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn oracle_foldr_sums_values() {
    // OTP: 20 = ets:foldr(fun({_,V},Acc) -> Acc+V end, 0, T)
    //           after inserting {1,5},{2,15}.
    // Source: lib/stdlib/src/ets.erl::foldr/3 (line 2529).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(5)]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(2), int(15)]))
        .unwrap();
    let mut proc = SumFoldProcess;
    let bif_return = reg
        .foldr(&mut proc, None, &tid, &owner, &nil(), int(0))
        .unwrap();
    let result = match bif_return {
        NativeOutcome::Return(t) => t,
        other => panic!("expected NativeOutcome::Return, got {:?}", other),
    };
    assert_eq!(result, int(20));
}

// ---------------------------------------------------------------------------
// update_counter bigint overflow + bigint field/incr acceptance
// (oracle entries: update_counter_int_overflow_promotes_to_bigint,
//  update_counter_bigint_incr_accepted, update_counter_bigint_field_accepted,
//  update_counter_bigint_result_exceeds_threshold_wraps)
// ---------------------------------------------------------------------------

#[test]
fn oracle_update_counter_int_overflow_promotes_to_bigint() {
    // OTP: 9223372036854775808 = ets:update_counter(T, 1, 1)
    //      after ets:insert(T, {1, 9223372036854775807}).
    // Verified against OTP 29.0.5.
    // Source: db_add_counter (erl_db_util.c lines 3206-3251) uses bignum
    // arithmetic; there is no wrapping.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(i64::MAX)]))
        .unwrap();
    let result = reg
        .update_counter(&tid, &owner, int(1), &int(1), None)
        .unwrap();
    let expected = bigint(NumBigInt::from(i64::MAX) + NumBigInt::from(1u8));
    assert_eq!(result, expected);
}

#[test]
fn oracle_update_counter_bigint_incr_accepted() {
    // OTP: 36893488147419103232 = ets:update_counter(T, 1, 1 bsl 65)
    //      after ets:insert(T, {1, 0}).
    // Verified against OTP 29.0.5.
    // Source: do_update_counter line 1576: `if (is_big(incr))` is valid.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(0)]))
        .unwrap();
    let big_incr = bigint(NumBigInt::from(1u8) << 65u32);
    let result = reg
        .update_counter(&tid, &owner, int(1), &big_incr, None)
        .unwrap();
    assert_eq!(result, big_incr);
}

#[test]
fn oracle_update_counter_bigint_field_accepted() {
    // OTP: 36893488147419103233 = ets:update_counter(T, 1, 1)
    //      after ets:insert(T, {1, 1 bsl 65}).
    // Verified against OTP 29.0.5.
    // Source: do_update_counter line 1594: `if (is_big(oldcnt))` is valid.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let big_field = bigint(NumBigInt::from(1u8) << 65u32);
    reg.insert(&tid, &owner, tuple(vec![int(1), big_field]))
        .unwrap();
    let result = reg
        .update_counter(&tid, &owner, int(1), &int(1), None)
        .unwrap();
    let expected = bigint((NumBigInt::from(1u8) << 65u32) + NumBigInt::from(1u8));
    assert_eq!(result, expected);
}

#[test]
fn oracle_update_counter_bigint_result_exceeds_threshold_wraps() {
    // OTP: 0 = ets:update_counter(T, 1, {2, 5, Max, 0})
    //      after ets:insert(T, {1, Max - 2})  where Max = i64::MAX.
    // Result = i64::MAX + 3 (a bigint) > i64::MAX (threshold) -> wraps to 0.
    // Verified against OTP 29.0.5.
    // Source: do_update_counter lines 1643-1649: CMP(newcnt, threshold) > 0.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(i64::MAX - 2)]))
        .unwrap();
    // {2, 5, i64::MAX, 0}: at position 2, add 5; if > i64::MAX wrap to 0.
    let op = tuple(vec![int(2), int(5), int(i64::MAX), int(0)]);
    let result = reg.update_counter(&tid, &owner, int(1), &op, None).unwrap();
    assert_eq!(result, int(0));
}

// ---------------------------------------------------------------------------
// B5: ets:select/3, ets:select/1, ets:select_delete/2, ets:match_delete/2
//
// These BIFs unblock Phoenix.Tracker.State's CRDT. Every entry below is a
// Tracker-shaped operation verified against OTP 29.0.5. The replica refs are
// `{name, vsn}` tuples (per Phoenix.Tracker.Replica.ref/1), so the `not_in/2`
// guard's `{rep}` constant becomes the OTP `{{name, vsn}}` constant-tuple
// constructor in guard Expr position.
//
// OTP verification harness (the spike escript, run against pinned OTP 29.0.5):
//   tracked_values_result=[{k2,m2}]
//   online_list_result=[{{topic2,p2,k2},m2,{{nodeb,222},0}}]
//   batch1=[{1,10},{2,20}]  batch2=[{3,30},{4,40}]  batch3={[{5,50}],'$end_of_table'}
//   select_delete_count=1   pids_remaining=[{pidB,topicY,keyY}]
//   select_delete_false_body_count=0
//   match_delete_remaining=[{pidB,t3,k3}]
//   select3_empty='$end_of_table'
// ---------------------------------------------------------------------------

fn ordered_set_table(reg: &mut EtsRegistry, owner: &ErlPid, name: &str) -> Term {
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    reg.new_table(atom_term(name), opts, owner.clone())
        .unwrap()
        .to_term()
}

fn dup_bag_table(reg: &mut EtsRegistry, owner: &ErlPid, name: &str) -> Term {
    let opts = TableOptions {
        table_type: TableType::DuplicateBag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    reg.new_table(atom_term(name), opts, owner.clone())
        .unwrap()
        .to_term()
}

// Drive a full select/3 + select/1 fold, collecting every batch's items.
// Mirrors Phoenix.Tracker.State.foldl over ets:select(table, ms, batch_size).
fn drain_select(reg: &EtsRegistry, first: Term) -> Vec<Term> {
    let mut acc = Vec::new();
    let mut cur = first;
    loop {
        match cur.view() {
            // '$end_of_table'
            ReprView::Atom(a) if a.atom().as_str() == "$end_of_table" => break,
            ReprView::Tuple(elems) if elems.len() == 2 => {
                acc.extend(term_to_list_vec(&elems[0]));
                cur = reg.select_continue(&elems[1]).unwrap();
            }
            other => panic!("unexpected select result: {other:?}"),
        }
    }
    acc
}

#[test]
fn oracle_select3_batches_ordered_set_then_end_of_table() {
    // OTP: T = ets:new(f,[ordered_set,public]), insert {1,10}..{5,50},
    //      {[{1,10},{2,20}], C1} = ets:select(T, [{'_',[],['$_']}], 2),
    //      {[{3,30},{4,40}], C2} = ets:select(C1),
    //      {[{5,50}], '$end_of_table'} = ets:select(C2).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "f");
    for i in 1i64..=5 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);

    let b1 = reg.select3(&tid, &owner, &ms, &Term::int(2)).unwrap();
    let ReprView::Tuple(b1e) = b1.view() else {
        panic!("select/3 must return a 2-tuple");
    };
    assert_eq!(
        term_to_list_vec(&b1e[0]),
        vec![tuple(vec![int(1), int(10)]), tuple(vec![int(2), int(20)])],
        "ordered_set batch 1 is key-ordered"
    );

    // Continuation resumes deterministically; full drain yields all 5 in order.
    let all = drain_select(&reg, b1);
    let expected: Vec<Term> = (1i64..=5)
        .map(|i| tuple(vec![int(i), int(i * 10)]))
        .collect();
    assert_eq!(all, expected);
}

#[test]
fn oracle_select3_limit_ge_size_then_end_of_table() {
    // OTP: limit >= size returns the whole table in one batch; select/1 on the
    //      continuation returns '$end_of_table'.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "f");
    for i in 1i64..=4 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);
    let b = reg.select3(&tid, &owner, &ms, &Term::int(10)).unwrap();
    let ReprView::Tuple(be) = b.view() else {
        panic!()
    };
    assert_eq!(term_to_list_vec(&be[0]).len(), 4);
    let next = reg.select_continue(&be[1]).unwrap();
    assert_eq!(next, atom_term("$end_of_table"));
}

#[test]
fn oracle_select3_no_match_returns_end_of_table() {
    // OTP: a spec that matches nothing returns '$end_of_table' directly
    //      (not {[], Cont}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "f");
    for i in 1i64..=4 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    // [{{'$1','_'},[{'>','$1',100}],['$_']}] -- matches no key.
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term(">"), atom_term("$1"), int(100)]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("$_")]),
    ])]);
    let r = reg.select3(&tid, &owner, &ms, &Term::int(2)).unwrap();
    assert_eq!(r, atom_term("$end_of_table"));
}

#[test]
fn oracle_select3_nonpositive_limit_raises_badarg() {
    // OTP: ets:select(T, MS, 0) raises error:badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "f");
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);
    assert!(reg.select3(&tid, &owner, &ms, &Term::int(0)).is_err());
}

#[test]
fn oracle_select3_tracker_online_list_not_in_guard() {
    // OTP online_list/1 shape (state.ex:138):
    //   :ets.select(values, [{{:_, :_, {:"$1", :_}}, not_in(:"$1", replicas), [:"$_"]}])
    // with not_in('$1', [RepA]) == [{'not', {'=:=', '$1', {RepA}}}] and
    // RepA = {nodea, 111} (a {name, vsn} replica ref).
    // Verified against OTP 29.0.5: online_list_result=[{{topic2,p2,k2},m2,{{nodeb,222},0}}]
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "values");
    let rep_a = tuple(vec![atom_term("nodea"), int(111)]);
    let rep_b = tuple(vec![atom_term("nodeb"), int(222)]);
    let obj_a = tuple(vec![
        tuple(vec![atom_term("topic1"), atom_term("p1"), atom_term("k1")]),
        atom_term("m1"),
        tuple(vec![rep_a.clone(), int(0)]),
    ]);
    let obj_b = tuple(vec![
        tuple(vec![atom_term("topic2"), atom_term("p2"), atom_term("k2")]),
        atom_term("m2"),
        tuple(vec![rep_b.clone(), int(0)]),
    ]);
    reg.insert(&tid, &owner, obj_a).unwrap();
    reg.insert(&tid, &owner, obj_b.clone()).unwrap();

    // head: {'_','_',{'$1','_'}}
    let head = tuple(vec![
        atom_term("_"),
        atom_term("_"),
        tuple(vec![atom_term("$1"), atom_term("_")]),
    ]);
    // guard: [{'not', {'=:=', '$1', {RepA}}}]  ({RepA} == constant-tuple ctor)
    let const_rep_a = tuple(vec![rep_a]);
    let eq = tuple(vec![atom_term("=:="), atom_term("$1"), const_rep_a]);
    let guard = tuple(vec![atom_term("not"), eq]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("$_")]),
    ])]);

    let r = reg.select(&tid, &owner, &ms).unwrap();
    // Only the nodeb object survives the not_in(nodea) filter.
    assert_eq!(term_to_list_vec(&r), vec![obj_b]);
}

#[test]
fn oracle_select_tracker_tracked_values_or_guard_and_body_tuple() {
    // OTP tracked_values/3 shape (state.ex:165-173):
    //   {{{topic, :_, :"$1"}, :"$2", {:"$3", :_}}, not_in(:"$3", down), [{{:"$1", :"$2"}}]}
    // not_in('$3', [RepA, RepB]) == [{'not', {'or', {'=:=','$3',{RepA}}, {'=:=','$3',{RepB}}}}]
    // body [{{'$1','$2'}}] builds the {key, meta} pair.
    // Verified against OTP 29.0.5: tracked_values_result=[{k2,m2}].
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "values");
    let rep_a = tuple(vec![atom_term("nodea"), int(111)]);
    let rep_b = tuple(vec![atom_term("nodeb"), int(222)]);
    // topic1 entries: one on nodea (filtered), one on nodeb (kept).
    reg.insert(
        &tid,
        &owner,
        tuple(vec![
            tuple(vec![atom_term("topic1"), atom_term("p1"), atom_term("k1")]),
            atom_term("m1"),
            tuple(vec![rep_a.clone(), int(0)]),
        ]),
    )
    .unwrap();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![
            tuple(vec![atom_term("topic1"), atom_term("p2"), atom_term("k2")]),
            atom_term("m2"),
            tuple(vec![rep_b.clone(), int(0)]),
        ]),
    )
    .unwrap();

    // head: {{topic1, '_', '$1'}, '$2', {'$3', '_'}}
    let head = tuple(vec![
        tuple(vec![atom_term("topic1"), atom_term("_"), atom_term("$1")]),
        atom_term("$2"),
        tuple(vec![atom_term("$3"), atom_term("_")]),
    ]);
    // guard: [{'not', {'or', {'=:=','$3',{RepA}}, {'=:=','$3',{RepB}}}}]
    // down_replicas = [RepA] only (nodea is down); nodeb stays online.
    let const_rep_a = tuple(vec![rep_a]);
    let eq_a = tuple(vec![atom_term("=:="), atom_term("$3"), const_rep_a]);
    let guard = tuple(vec![atom_term("not"), eq_a]);
    // body: [{{'$1','$2'}}]
    let body = list(vec![tuple(vec![tuple(vec![
        atom_term("$1"),
        atom_term("$2"),
    ])])]);
    let ms = list(vec![tuple(vec![head, list(vec![guard]), body])]);

    let r = reg.select(&tid, &owner, &ms).unwrap();
    // Only the nodeb entry survives -> {k2, m2}.
    assert_eq!(
        term_to_list_vec(&r),
        vec![tuple(vec![atom_term("k2"), atom_term("m2")])]
    );
}

#[test]
fn oracle_select_delete_tracker_values_spec_returns_count_and_deletes() {
    // OTP (state.ex:571): 1 = :ets.select_delete(values,
    //   [{{{topic, pid, key}, :_, :_}, [], [true]}]).
    // Verified against OTP 29.0.5: select_delete_count=1, the matched row gone.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "values");
    let target_key = tuple(vec![
        atom_term("topicX"),
        atom_term("pidX"),
        atom_term("keyX"),
    ]);
    reg.insert(
        &tid,
        &owner,
        tuple(vec![target_key.clone(), atom_term("m1"), atom_term("c1")]),
    )
    .unwrap();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![
            tuple(vec![
                atom_term("topicY"),
                atom_term("pidY"),
                atom_term("keyY"),
            ]),
            atom_term("m2"),
            atom_term("c2"),
        ]),
    )
    .unwrap();
    // head: {{topicX, pidX, keyX}, '_', '_'}, guard [], body [true]
    let head = tuple(vec![target_key.clone(), atom_term("_"), atom_term("_")]);
    let ms = list(vec![tuple(vec![
        head,
        nil(),
        list(vec![atom_term("true")]),
    ])]);
    let count = reg.select_delete(&tid, &owner, &ms).unwrap();
    assert_eq!(count, int(1), "select_delete returns the deleted count");
    // The matched row is gone; the other remains.
    assert!(reg.lookup(&tid, &owner, target_key).unwrap() == nil());
    assert_eq!(
        reg.tab2list(&tid, &owner)
            .map(|t| term_to_list_vec(&t).len())
            .unwrap(),
        1
    );
}

#[test]
fn oracle_select_delete_false_body_deletes_nothing() {
    // OTP: a body that yields a non-`true` value deletes nothing (count 0).
    // Verified against OTP 29.0.5: select_delete_false_body_count=0.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "v");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    // [{'_', [], [false]}] -- body is the atom false.
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("false")]),
    ])]);
    let count = reg.select_delete(&tid, &owner, &ms).unwrap();
    assert_eq!(count, int(0));
    assert_eq!(
        reg.tab2list(&tid, &owner)
            .map(|t| term_to_list_vec(&t).len())
            .unwrap(),
        1
    );
}

#[test]
fn oracle_select_delete_pids_spec_duplicate_bag() {
    // OTP (state.ex:572): 1 = :ets.select_delete(pids,
    //   [{{pid, topic, key}, [], [true]}]) on the duplicate_bag pids table.
    // Verified against OTP 29.0.5: pids_remaining=[{pidB,topicY,keyY}].
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = dup_bag_table(&mut reg, &owner, "pids");
    reg.insert(
        &tid,
        &owner,
        tuple(vec![
            atom_term("pidA"),
            atom_term("topicX"),
            atom_term("keyX"),
        ]),
    )
    .unwrap();
    let surviving = tuple(vec![
        atom_term("pidB"),
        atom_term("topicY"),
        atom_term("keyY"),
    ]);
    reg.insert(&tid, &owner, surviving.clone()).unwrap();
    let head = tuple(vec![
        atom_term("pidA"),
        atom_term("topicX"),
        atom_term("keyX"),
    ]);
    let ms = list(vec![tuple(vec![
        head,
        nil(),
        list(vec![atom_term("true")]),
    ])]);
    let count = reg.select_delete(&tid, &owner, &ms).unwrap();
    assert_eq!(count, int(1));
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![surviving]
    );
}

#[test]
fn oracle_match_delete_tracker_pids_pattern_duplicate_bag() {
    // OTP (state.ex:358,516): :ets.match_delete(pids, Pattern) deletes all
    //   objects matching Pattern, returns true.
    // Verified against OTP 29.0.5: match_delete_remaining=[{pidB,t3,k3}].
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = dup_bag_table(&mut reg, &owner, "pids");
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("pidA"), atom_term("t1"), atom_term("k1")]),
    )
    .unwrap();
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("pidA"), atom_term("t2"), atom_term("k2")]),
    )
    .unwrap();
    let surviving = tuple(vec![atom_term("pidB"), atom_term("t3"), atom_term("k3")]);
    reg.insert(&tid, &owner, surviving.clone()).unwrap();
    // Pattern {pidA, '_', '_'} -- delete all rows for pidA.
    let pattern = tuple(vec![atom_term("pidA"), atom_term("_"), atom_term("_")]);
    let r = reg.match_delete(&tid, &owner, &pattern).unwrap();
    assert_eq!(r, atom_term("true"), "match_delete returns true");
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![surviving]
    );
}

#[test]
fn oracle_match_delete_whole_pid_pattern() {
    // OTP (state.ex:358): :ets.match_delete(pids, pid) where the pattern is a
    //   bare value matches objects equal to that value. For the pids table the
    //   stored objects are {pid, topic, key}; a bare-atom pattern matches none
    //   (no tuple equals the atom), so the table is unchanged but true is
    //   returned. Models the leave path's whole-key match_delete.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = dup_bag_table(&mut reg, &owner, "pids");
    reg.insert(
        &tid,
        &owner,
        tuple(vec![atom_term("pidA"), atom_term("t1"), atom_term("k1")]),
    )
    .unwrap();
    // A whole-object pattern that matches the stored object exactly.
    let pattern = tuple(vec![atom_term("pidA"), atom_term("t1"), atom_term("k1")]);
    let r = reg.match_delete(&tid, &owner, &pattern).unwrap();
    assert_eq!(r, atom_term("true"));
    assert!(reg.tab2list(&tid, &owner).map(|t| t == nil()).unwrap());
}

// ---------------------------------------------------------------------------
// Guard equality: == arithmetic vs =:= exact; cross-type term order; strict
// expr position (bare tuple rejected, {{...}} ctor accepted).
//
// All verified against OTP 29.0.5 via `cargo xtask gen-ets-oracle` spot-checks
// 10-12 and the matching ets_oracle.toml entries.
// ---------------------------------------------------------------------------

#[test]
fn oracle_guard_arith_eq_coerces_int_float() {
    // OTP: [matched] = ets:select(T, [{{'$1','_'}, [{'==','$1',1.0}], [matched]}])
    //      after insert {1, a}. `==` is arithmetic: 1 == 1.0 is true.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term("=="), atom_term("$1"), Term::float(1.0)]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("matched")]),
    ])]);
    let r = reg.select(&tid, &owner, &ms).unwrap();
    assert_eq!(term_to_list_vec(&r), vec![atom_term("matched")]);
}

#[test]
fn oracle_guard_exact_eq_does_not_coerce_int_float() {
    // OTP: [] = ets:select(T, [{{'$1','_'}, [{'=:=','$1',1.0}], [matched]}])
    //      after insert {1, a}. `=:=` is exact: 1 =:= 1.0 is false.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term("=:="), atom_term("$1"), Term::float(1.0)]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("matched")]),
    ])]);
    let r = reg.select(&tid, &owner, &ms).unwrap();
    assert_eq!(r, nil(), "1 =:= 1.0 is false -> no match");
}

#[test]
fn oracle_guard_cross_type_number_lt_atom() {
    // OTP: number < atom in BEAM term order. {'<','$1','$2'} with $1=1, $2=a
    //      is true. Verifies the guard `<` uses BEAM total term order.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let guard = tuple(vec![atom_term("<"), atom_term("$1"), atom_term("$2")]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("matched")]),
    ])]);
    let r = reg.select(&tid, &owner, &ms).unwrap();
    assert_eq!(term_to_list_vec(&r), vec![atom_term("matched")]);
}

#[test]
fn oracle_guard_cross_type_atom_lt_tuple() {
    // OTP: atom < tuple in BEAM term order. {'<','$2',{{x}}} with $2=a is true.
    // `{{x}}` is the constant-tuple ctor for the 1-tuple {x}.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("_"), atom_term("$2")]);
    // {{x}} -- arity-1 tuple wrapping the 1-tuple {x}: the ctor for {x}.
    let const_tuple_x = tuple(vec![tuple(vec![atom_term("x")])]);
    let guard = tuple(vec![atom_term("<"), atom_term("$2"), const_tuple_x]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("matched")]),
    ])]);
    let r = reg.select(&tid, &owner, &ms).unwrap();
    assert_eq!(term_to_list_vec(&r), vec![atom_term("matched")]);
}

// ---------------------------------------------------------------------------
// Ordering comparators are ARITHMETIC (erts_cmp exact=0), not the BEAM total
// order. A mixed int/float numeric tie (1 vs 1.0) is EQUAL, so `1 < 1.0` is
// false and `1 =< 1.0` is true -- previously a silent wrong result under
// `Term: Ord`. Cross-type ordering (number < atom) is preserved (see the
// oracle_guard_cross_type_* tests above). Every expected value probed live on
// OTP 29.0.5 via ets:match_spec_run; see the ets_oracle.toml entries
// guard_{lt,le,gt,ge}_int_vs_equal_float_*.
// ---------------------------------------------------------------------------

/// Run `[{ {'$1','_'}, [{Op, '$1', Rhs}], [matched] }]` over a single-row
/// ordered_set `{1, a}`; returns true iff the row is selected.
fn select_cmp_row(op: &str, rhs: Term) -> bool {
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let guard = tuple(vec![atom_term(op), atom_term("$1"), rhs]);
    let ms = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![atom_term("matched")]),
    ])]);
    let r = reg.select(&tid, &owner, &ms).unwrap();
    !matches!(r.view(), ReprView::Nil)
}

#[test]
fn oracle_guard_comparators_int_vs_equal_float_are_arithmetic() {
    // OTP 29.0.5, row {1}: 1 and 1.0 are arithmetically equal, so the strict
    // comparators are false and the non-strict ones are true.
    let float_one = Term::float(1.0);
    assert!(
        !select_cmp_row("<", float_one.clone()),
        "1 < 1.0 must be false (arithmetic order)"
    );
    assert!(
        !select_cmp_row(">", float_one.clone()),
        "1 > 1.0 must be false (arithmetic order)"
    );
    assert!(
        select_cmp_row("=<", float_one.clone()),
        "1 =< 1.0 must be true (arithmetic order)"
    );
    assert!(
        select_cmp_row(">=", float_one),
        "1 >= 1.0 must be true (arithmetic order)"
    );
}

#[test]
fn oracle_guard_comparators_unequal_float_order_by_value() {
    // OTP 29.0.5: unequal numeric values order by arithmetic value across
    // int/float; the tie handling does not disturb this.
    assert!(
        select_cmp_row("<", Term::float(2.0)),
        "1 < 2.0 must be true"
    );
    assert!(
        !select_cmp_row("<", Term::float(0.5)),
        "1 < 0.5 must be false"
    );
}

#[test]
fn oracle_guard_comparators_cross_type_term_order_preserved() {
    // OTP 29.0.5: the arithmetic tie applies only between two NUMBERS. A
    // number vs an atom still orders by the standard term-type rank
    // (number < atom), so `1 < a` is true and `1 >= a` is false.
    assert!(
        select_cmp_row("<", atom_term("a")),
        "1 < a must be true (number < atom)"
    );
    assert!(
        select_cmp_row("=<", atom_term("a")),
        "1 =< a must be true (number < atom)"
    );
    assert!(
        !select_cmp_row(">=", atom_term("a")),
        "1 >= a must be false (number < atom)"
    );
}

#[test]
fn oracle_bare_tuple_in_expr_position_raises_badarg() {
    // OTP: a bare {'$1','$2'} body raises badarg ("tuples are written
    // {{ ... }}"). DREAM must reject it -- compile fails -> select BadArg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), int(2)]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let bare_body = list(vec![tuple(vec![atom_term("$1"), atom_term("$2")])]);
    let ms = list(vec![tuple(vec![head, nil(), bare_body])]);
    let r = reg.select(&tid, &owner, &ms);
    assert_eq!(
        r,
        Err(EtsError::BadArg),
        "bare tuple in expr position must raise badarg"
    );
}

#[test]
fn oracle_double_brace_tuple_ctor_in_expr_position_builds_tuple() {
    // OTP: [{2,1}] = ets:select(T, [{{'$1','$2'}, [], [{{'$2','$1'}}]}])
    //      after insert {1, 2}. The {{'$2','$1'}} ctor builds the swap tuple.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "t");
    reg.insert(&tid, &owner, tuple(vec![int(1), int(2)]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    // [{{'$2','$1'}}] -- arity-1 tuple wrapping {'$2','$1'}: builds {$2,$1}.
    let ctor_body = list(vec![tuple(vec![tuple(vec![
        atom_term("$2"),
        atom_term("$1"),
    ])])]);
    let ms = list(vec![tuple(vec![head, nil(), ctor_body])]);
    let r = reg.select(&tid, &owner, &ms).unwrap();
    assert_eq!(term_to_list_vec(&r), vec![tuple(vec![int(2), int(1)])]);
}

#[test]
fn oracle_select3_empty_table_returns_end_of_table() {
    // OTP: ets:select(EmptyTable, MS, 10) = '$end_of_table'.
    // Verified against OTP 29.0.5: select3_empty='$end_of_table'.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let tid = reg
        .new_table(atom_term("e"), opts, owner.clone())
        .unwrap()
        .to_term();
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);
    let r = reg.select3(&tid, &owner, &ms, &Term::int(10)).unwrap();
    assert_eq!(r, atom_term("$end_of_table"));
}

// ---------------------------------------------------------------------------
// ets:select_count/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_select_count_returns_matching_count() {
    // OTP: T = ets:new(t,[]), ets:insert(T,{1,a}), ets:insert(T,{2,b}),
    //       ets:insert(T,{3,a}),
    //       2 = ets:select_count(T, [{{'_',a},[],[true]}]).
    // Verified against OTP 29.0.5.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(2), atom_term("b")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(3), atom_term("a")]))
        .unwrap();
    // Match spec: [{{ '_', a }, [], [true]}] -- count tuples with second element = a.
    let head = tuple(vec![atom_term("_"), atom_term("a")]);
    let ms = list(vec![tuple(vec![
        head,
        nil(),
        list(vec![atom_term("true")]),
    ])]);
    let r = reg.select_count(&tid, &owner, &ms).unwrap();
    assert_eq!(r, int(2), "select_count returns 2 for two matching rows");
}

#[test]
fn oracle_select_count_empty_table_returns_zero() {
    // OTP: 0 = ets:select_count(EmptyTab, [{_, [], [true]}]).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("true")]),
    ])]);
    let r = reg.select_count(&tid, &owner, &ms).unwrap();
    assert_eq!(r, int(0));
}

#[test]
fn oracle_select_count_false_body_counts_nothing() {
    // OTP: body must evaluate to `true` to be counted; [false] body -> 0.
    // OTP source: erl_db_hash.c::select_count_on_match_res line 2700.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), int(2)]))
        .unwrap();
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("false")]),
    ])]);
    let r = reg.select_count(&tid, &owner, &ms).unwrap();
    assert_eq!(r, int(0), "false body counts nothing");
}

// ---------------------------------------------------------------------------
// ets:rename/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_rename_named_table_changes_lookup() {
    // OTP: T = ets:new(old, [named_table]), new = ets:rename(old, new),
    //       undefined = ets:whereis(old), new = ets:info(new, name).
    // Verified against OTP 29.0.5.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        named_table: true,
        ..TableOptions::default()
    };
    let _id = reg
        .new_table(atom_term("old"), opts, owner.clone())
        .unwrap();
    let old_tid = atom_term("old");
    let result = reg.rename(&old_tid, &owner, atom_term("new")).unwrap();
    assert_eq!(result, atom_term("new"), "rename returns the new name");
    // Old name must be gone.
    assert!(
        reg.get_by_name("old").is_none(),
        "old name removed from index"
    );
    // New name must resolve.
    assert!(
        reg.get_by_name("new").is_some(),
        "new name present in index"
    );
}

#[test]
fn oracle_rename_non_atom_new_name_raises_badarg() {
    // OTP: ets:rename(T, 42) -> error:badarg (non-atom new name).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    assert!(reg.rename(&tid, &owner, int(42)).is_err());
}

#[test]
fn oracle_rename_to_duplicate_name_raises_error() {
    // OTP: ets:rename(T1, T2name) raises when T2name is already a named table.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        named_table: true,
        ..TableOptions::default()
    };
    reg.new_table(atom_term("t1"), opts.clone(), owner.clone())
        .unwrap();
    reg.new_table(atom_term("t2"), opts, owner.clone()).unwrap();
    let t1_tid = atom_term("t1");
    // Renaming t1 to t2 (already exists as another table) should fail.
    assert!(reg.rename(&t1_tid, &owner, atom_term("t2")).is_err());
}

// ---------------------------------------------------------------------------
// ets:take/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_take_removes_and_returns_objects() {
    // OTP: T = ets:new(t,[]), ets:insert(T,{k,1}),
    //       [{k,1}] = ets:take(T,k), [] = ets:lookup(T,k).
    // Verified against OTP 29.0.5.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    let obj = tuple(vec![atom_term("k"), int(1)]);
    reg.insert(&tid, &owner, obj.clone()).unwrap();
    let taken = reg.take(&tid, &owner, atom_term("k")).unwrap();
    assert_eq!(
        term_to_list_vec(&taken),
        vec![obj],
        "take returns the removed objects"
    );
    let after = reg.lookup(&tid, &owner, atom_term("k")).unwrap();
    assert_eq!(after, nil(), "key is gone after take");
}

#[test]
fn oracle_take_missing_key_returns_empty_list() {
    // OTP: [] = ets:take(T, missing_key).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    let result = reg.take(&tid, &owner, atom_term("no_such_key")).unwrap();
    assert_eq!(result, nil());
}

#[test]
fn oracle_take_bag_removes_all_objects_for_key() {
    // OTP: T = ets:new(b,[bag,public]),
    //       ets:insert(T,{1,a}), ets:insert(T,{1,b}),
    //       [{1,a},{1,b}] = lists:sort(ets:take(T,1)), [] = ets:lookup(T,1).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: dreamvm_ets::TableType::Bag,
        ..TableOptions::default()
    };
    let tid = reg
        .new_table(atom_term("b"), opts, owner.clone())
        .unwrap()
        .to_term();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("b")]))
        .unwrap();
    let taken = reg.take(&tid, &owner, int(1)).unwrap();
    let mut taken_vec = term_to_list_vec(&taken);
    taken_vec.sort();
    let mut expected = vec![
        tuple(vec![int(1), atom_term("a")]),
        tuple(vec![int(1), atom_term("b")]),
    ];
    expected.sort();
    assert_eq!(taken_vec, expected, "take returns both bag objects");
    assert_eq!(reg.lookup(&tid, &owner, int(1)).unwrap(), nil(), "key gone");
}

// ---------------------------------------------------------------------------
// ets:safe_fixtable/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_safe_fixtable_true_returns_true() {
    // OTP: true = ets:safe_fixtable(T, true).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    let r = reg.safe_fixtable(&tid, &owner, &atom_term("true")).unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn oracle_safe_fixtable_false_returns_true() {
    // OTP: true = ets:safe_fixtable(T, false).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    let r = reg
        .safe_fixtable(&tid, &owner, &atom_term("false"))
        .unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn oracle_safe_fixtable_non_boolean_raises_badarg() {
    // OTP: ets:safe_fixtable(T, maybe) -> error:badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    assert!(
        reg.safe_fixtable(&tid, &owner, &atom_term("maybe"))
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// ets:setopts/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_setopts_heir_none_clears_heir() {
    // OTP: true = ets:setopts(T, {heir, none}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let opt = tuple(vec![atom_term("heir"), atom_term("none")]);
    let r = reg.setopts(&tid, &owner, &opt).unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn oracle_setopts_protection_public_changes_access() {
    // OTP: true = ets:setopts(T, {protection, public}).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        access: dreamvm_ets::AccessMode::Private,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let opt = tuple(vec![atom_term("protection"), atom_term("public")]);
    let r = reg.setopts(&tid, &owner, &opt).unwrap();
    assert_eq!(r, atom_term("true"));
    // Verify: another process can now read.
    let other = make_pid(2);
    assert!(
        reg.lookup(&tid, &other, int(1)).is_ok(),
        "public table readable by non-owner after setopts"
    );
}

#[test]
fn oracle_setopts_bad_option_raises_badarg() {
    // OTP: ets:setopts(T, {unknown_option, foo}) -> error:badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let opt = tuple(vec![atom_term("unknown_option"), atom_term("foo")]);
    assert!(reg.setopts(&tid, &owner, &opt).is_err());
}

#[test]
fn oracle_setopts_by_non_owner_raises_error() {
    // OTP: only the table owner may call setopts/2.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let other = make_pid(2);
    let opts = TableOptions {
        access: dreamvm_ets::AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let opt = tuple(vec![atom_term("heir"), atom_term("none")]);
    assert!(reg.setopts(&tid, &other, &opt).is_err());
}

// ---------------------------------------------------------------------------
// ets:match_spec_compile/1 + ets:match_spec_run/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_match_spec_compile_returns_reference() {
    // OTP 29.0.5: CMS = ets:match_spec_compile([{{'_','$1'},[],[foo]}]),
    //   is_reference(CMS) =:= true.
    // N5: DREAM mints an opaque reference (was {'$dream_ms', Spec}).
    let mut reg = new_registry();
    let spec = list(vec![tuple(vec![
        tuple(vec![atom_term("_"), atom_term("$1")]),
        nil(),
        list(vec![atom_term("foo")]),
    ])]);
    let cms = reg.match_spec_compile(&spec).unwrap();
    assert!(
        matches!(cms.view(), ReprView::Ref(_)),
        "compiled MS must be a reference (is_reference=true), got {cms:?}"
    );
    assert!(
        reg.is_compiled_ms(&cms),
        "the minted reference must be recognised as a compiled ms"
    );
}

#[test]
fn oracle_match_spec_compile_bad_spec_raises_badarg() {
    // OTP: ets:match_spec_compile(not_a_list) -> error:badarg.
    let mut reg = new_registry();
    assert!(reg.match_spec_compile(&atom_term("not_a_list")).is_err());
}

#[test]
fn oracle_match_spec_run_resolves_reference_handle() {
    // The minted reference must round-trip through match_spec_run/2 exactly
    // as before -- N5 changes the handle repr (tuple -> ref), not the
    // run semantics.
    // OTP 29.0.5: CMS = ets:match_spec_compile([{{'$1','_'},[],['$1']}]),
    //   [a] = ets:match_spec_run([{a,1}], CMS).
    let mut reg = new_registry();
    let caller = make_pid(1);
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![atom_term("$1")])])]);
    let cms = reg.match_spec_compile(&spec).unwrap();
    assert!(
        matches!(cms.view(), ReprView::Ref(_)),
        "compiled MS must be a reference"
    );
    let items = list(vec![tuple(vec![atom_term("a"), int(1)])]);
    let result = reg.match_spec_run(&items, &caller, &cms).unwrap();
    assert_eq!(term_to_list_vec(&result), vec![atom_term("a")]);
}

#[test]
fn oracle_is_compiled_ms_false_for_fabricated_reference() {
    // A reference that did NOT come from match_spec_compile/1 is not a
    // compiled MS. A user cannot forge OTP's magic ref either; N5 mirrors
    // that by recognising only references the registry minted.
    let mut reg = new_registry();
    // make_ref-style fabricated reference (not in the compiled_ms table).
    let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
    let fab = erly_symbols::Ref::new(node, 0, &[7, 0, 0]).unwrap();
    let fab_term = Term::reference(dreamvm_term::Ref::external(fab));
    assert!(
        !reg.is_compiled_ms(&fab_term),
        "a fabricated reference must not be a compiled MS"
    );
    // And a genuine one is.
    let spec = list(vec![tuple(vec![
        atom_term("$1"),
        nil(),
        list(vec![atom_term("$1")]),
    ])]);
    let cms = reg.match_spec_compile(&spec).unwrap();
    assert!(reg.is_compiled_ms(&cms));
}

// ---------------------------------------------------------------------------
// ets:new/2 tid is a reference (N5, OTP 27+)
// ---------------------------------------------------------------------------

#[test]
fn oracle_new_anonymous_tid_is_a_reference() {
    // OTP 29.0.5: is_reference(ets:new(t, [])) =:= true,
    //   is_integer(ets:new(t, [])) =:= false.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = reg.tid_term_for(id).unwrap();
    assert!(
        matches!(tid.view(), ReprView::Ref(_)),
        "anonymous ets tid must be a reference (is_reference=true), got {tid:?}"
    );
    assert!(
        !matches!(tid.view(), ReprView::Int(_)),
        "anonymous ets tid must NOT be an integer (is_integer=false)"
    );
}

#[test]
fn oracle_named_table_tid_is_the_atom_name_in_all_and_returns() {
    // OTP 29.0.5: a named_table's `ets:new/2` return and its `ets:all/0`
    // listing are the atom NAME (not the tid). Only the underlying
    // ets:whereis/1 surfaces the reference. This pins the named/anonymous
    // asymmetry N5 must preserve.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let opts = TableOptions {
        named_table: true,
        ..TableOptions::default()
    };
    let _id = reg
        .new_table(atom_term("my_named"), opts, owner.clone())
        .unwrap();
    let all = reg.all_table_terms();
    assert!(
        all.contains(&atom_term("my_named")),
        "ets:all/0 must list a named table under its atom name, got {all:?}"
    );
    assert!(
        !all.iter().any(|t| matches!(t.view(), ReprView::Ref(_))),
        "a named-only registry must surface no reference tids in ets:all/0"
    );
}

#[test]
fn oracle_reference_tid_resolves_for_every_op() {
    // The reference tid `ets:new/2` returns must be usable for every
    // `ets:*` op (insert/lookup/member/info/delete), matching OTP where the
    // returned ref is the table handle.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = reg.tid_term_for(id).unwrap();
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let looked = reg.lookup(&tid, &owner, int(1)).unwrap();
    assert_eq!(
        term_to_list_vec(&looked),
        vec![tuple(vec![int(1), atom_term("a")])],
        "lookup via the reference tid must return the row"
    );
    assert_eq!(reg.member(&tid, &owner, int(1)).unwrap(), atom_term("true"));
    // ets:all/0 lists the anonymous table under its reference tid.
    assert!(
        reg.all_table_terms().contains(&tid),
        "ets:all/0 must list the anonymous table under its reference tid"
    );
    // After delete the reference no longer resolves.
    reg.delete(&tid, &owner).unwrap();
    assert!(
        reg.lookup(&tid, &owner, int(1)).is_err(),
        "a deleted table's reference tid must no longer resolve"
    );
}

#[test]
fn oracle_distinct_tables_get_distinct_reference_tids() {
    // Two tables created back to back have distinct reference tids
    // (OTP mints a fresh ref per table; term ordering distinguishes them).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let a = reg
        .new_table(atom_term("a"), TableOptions::default(), owner.clone())
        .unwrap();
    let b = reg
        .new_table(atom_term("b"), TableOptions::default(), owner.clone())
        .unwrap();
    let ta = reg.tid_term_for(a).unwrap();
    let tb = reg.tid_term_for(b).unwrap();
    assert_ne!(ta, tb, "distinct tables must have distinct reference tids");
}

#[test]
fn oracle_match_spec_run_applies_compiled_ms() {
    // OTP: CMS = ets:match_spec_compile([{{'$1','_'},[],[{{'$1',found}}]}]),
    //       [{foo,found}] = ets:match_spec_run([{foo,bar}], CMS).
    // Verified against OTP 29.0.5:
    //   CMS = ets:match_spec_compile([{{'$1','_'},[],[{{'$1',found}}]}]),
    //   [{foo,found}] = ets:match_spec_run([{foo,bar}], CMS).
    let mut reg = new_registry();
    let caller = make_pid(1);
    // Build spec: [{{'$1','_'},[],[{{'$1',found}}]}]
    // Body {{...}} ctor: arity-1 tuple wrapping the inner tuple.
    let head = tuple(vec![atom_term("$1"), atom_term("_")]);
    let body_inner = tuple(vec![atom_term("$1"), atom_term("found")]);
    let body_ctor = tuple(vec![body_inner]); // {{$1, found}}
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_ctor])])]);
    let cms = reg.match_spec_compile(&spec).unwrap();

    let input_list = list(vec![tuple(vec![atom_term("foo"), atom_term("bar")])]);
    let result = reg.match_spec_run(&input_list, &caller, &cms).unwrap();
    let results = term_to_list_vec(&result);
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0],
        tuple(vec![atom_term("foo"), atom_term("found")]),
        "match_spec_run applies the compiled spec"
    );
}

#[test]
fn oracle_match_spec_run_filters_non_matching() {
    // OTP: items that don't match are excluded.
    // CMS = ets:match_spec_compile([{{a,'_'},[],[matched]}]),
    // [matched] = ets:match_spec_run([{a,1},{b,2}], CMS).
    let mut reg = new_registry();
    let caller = make_pid(1);
    let head = tuple(vec![atom_term("a"), atom_term("_")]);
    let spec = list(vec![tuple(vec![
        head,
        nil(),
        list(vec![atom_term("matched")]),
    ])]);
    let cms = reg.match_spec_compile(&spec).unwrap();

    let items = list(vec![
        tuple(vec![atom_term("a"), int(1)]),
        tuple(vec![atom_term("b"), int(2)]),
    ]);
    let result = reg.match_spec_run(&items, &caller, &cms).unwrap();
    assert_eq!(term_to_list_vec(&result), vec![atom_term("matched")]);
}

#[test]
fn oracle_match_spec_run_invalid_cms_raises_badarg() {
    // ets:match_spec_run([], not_a_compiled_ms) -> error:badarg.
    let reg = new_registry();
    let caller = make_pid(1);
    assert!(
        reg.match_spec_run(&nil(), &caller, &atom_term("not_a_cms"))
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// ets:repair_continuation/2
// ---------------------------------------------------------------------------

#[test]
fn oracle_repair_continuation_returns_cont_unchanged() {
    // OTP: ets:repair_continuation(Cont, MS) = Cont (when Cont is already valid).
    // DREAM continuations are pure terms; repair is a no-op.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap()
        .to_term();
    for i in 1i64..=5 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);
    // Get a real continuation from select/3.
    let b1 = reg.select3(&tid, &owner, &ms, &Term::int(2)).unwrap();
    let ReprView::Tuple(b1e) = b1.view() else {
        panic!()
    };
    let cont = b1e[1].clone();

    // repair_continuation with the same MS returns the continuation unchanged.
    let repaired = reg.repair_continuation(&cont, &ms).unwrap();
    assert_eq!(repaired, cont, "repair_continuation returns cont unchanged");
}

#[test]
fn oracle_repair_continuation_end_of_table_passes_through() {
    // OTP: repair_continuation('$end_of_table', MS) = '$end_of_table'.
    let reg = new_registry();
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);
    let eot = atom_term("$end_of_table");
    let r = reg.repair_continuation(&eot, &ms).unwrap();
    assert_eq!(r, eot);
}

#[test]
fn oracle_repair_continuation_bad_cont_raises_badarg() {
    // ets:repair_continuation(bad_term, MS) -> error:badarg.
    let reg = new_registry();
    let ms = list(vec![tuple(vec![
        atom_term("_"),
        nil(),
        list(vec![atom_term("$_")]),
    ])]);
    assert!(
        reg.repair_continuation(&atom_term("bad_cont"), &ms)
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Match-spec list construction in expr position (dmc_list)
//
// OTP routes a LIST in a match-spec body/guard through `dmc_list`
// (erl_db_util.c:4269, dispatched from dmc_expr at line 5610), which compiles
// the CAR and the CDR recursively via `dmc_expr`. A `'$N'` list element
// substitutes its BOUND value (not the literal atom), a call form is
// evaluated, and an OTP-illegal element (bare tuple, unbound var) fails to
// compile -> badarg. Proper lists nest cons cells down to a literal `[]`;
// improper lists end in a non-nil tail expression. All expected values probed
// live on OTP 29.0.5 -- see the otp_verification scripts in the matching
// ets_oracle.toml entries.
// ---------------------------------------------------------------------------

/// A public set table holding the single row {a,1,2}, keyed on element 1.
fn list_ctor_table(reg: &mut EtsRegistry, owner: &ErlPid) -> Term {
    let opts = TableOptions {
        table_type: TableType::Set,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    reg.insert(&tid, owner, tuple(vec![atom_term("a"), int(1), int(2)]))
        .unwrap();
    tid
}

/// Run `ets:select(T, [{Head, Guards, [BodyExpr]}])` and return the rows.
fn select_one_body(
    reg: &EtsRegistry,
    tid: &Term,
    owner: &ErlPid,
    head: Term,
    guards: Vec<Term>,
    body_expr: Term,
) -> Vec<Term> {
    let clause = tuple(vec![head, list(guards), list(vec![body_expr])]);
    let result = reg.select(tid, owner, &list(vec![clause])).unwrap();
    term_to_list_vec(&result)
}

fn head3() -> Term {
    tuple(vec![atom_term("$1"), atom_term("$2"), atom_term("$3")])
}

#[test]
fn oracle_select_body_list_substitutes_bound_vars() {
    // OTP 29.0.5 (escript probe, row {a,1,2}):
    //   [[1,2]]   = ets:select(T, [{{'$1','$2','$3'}, [], [['$2','$3']]}]),
    //   [[a,1]]   = ets:select(T, [{{'$1','$2','$3'}, [], [['$1','$2']]}]),
    //   [[1,foo]] = ets:select(T, [{{'$1','$2','$3'}, [], [['$2',foo]]}]),
    //   [[[1]]]   = ets:select(T, [{{'$1','$2','$3'}, [], [[['$2']]]}]).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = list_ctor_table(&mut reg, &owner);

    let nested = list(vec![atom_term("$2"), atom_term("$3")]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], nested),
        vec![list(vec![int(1), int(2)])]
    );

    let flat = list(vec![atom_term("$1"), atom_term("$2")]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], flat),
        vec![list(vec![atom_term("a"), int(1)])]
    );

    let mixed = list(vec![atom_term("$2"), atom_term("foo")]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], mixed),
        vec![list(vec![int(1), atom_term("foo")])]
    );

    let deep = list(vec![list(vec![atom_term("$2")])]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], deep),
        vec![list(vec![list(vec![int(1)])])]
    );
}

#[test]
fn oracle_select_body_improper_list_substitutes_both_ends() {
    // OTP 29.0.5 (row {a,1,2}):
    //   [[1|2]]   = ets:select(T, [{{'$1','$2','$3'}, [], [['$2'|'$3']]}]),
    //   [[1|foo]] = ets:select(T, [{{'$1','$2','$3'}, [], [['$2'|foo]]}]).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = list_ctor_table(&mut reg, &owner);

    let improper_vars = cons(atom_term("$2"), atom_term("$3"));
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], improper_vars),
        vec![cons(int(1), int(2))]
    );

    let improper_lit = cons(atom_term("$2"), atom_term("foo"));
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], improper_lit),
        vec![cons(int(1), atom_term("foo"))]
    );
}

#[test]
fn oracle_select_body_list_element_evaluates_calls() {
    // OTP 29.0.5 (row {a,1,2}):
    //   [[2]]     = ets:select(T, [{{'$1','$2','$3'}, [], [[{'+','$2',1}]]}]),
    //   [[{1,2}]] = ets:select(T, [{{'$1','$2','$3'}, [], [[{{'$2','$3'}}]]}]),
    //   [[{x,y}]] = ets:select(T, [{{'$1','$2','$3'}, [], [[{const,{x,y}}]]}]).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = list_ctor_table(&mut reg, &owner);

    let plus = list(vec![tuple(vec![atom_term("+"), atom_term("$2"), int(1)])]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], plus),
        vec![list(vec![int(2)])]
    );

    // {{'$2','$3'}} -- the tuple ctor inside the list builds {1,2}.
    let tuple_ctor = list(vec![tuple(vec![tuple(vec![
        atom_term("$2"),
        atom_term("$3"),
    ])])]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], tuple_ctor),
        vec![list(vec![tuple(vec![int(1), int(2)])])]
    );

    // {const, {x,y}} inside the list -- a literal tuple value.
    let const_form = list(vec![tuple(vec![
        atom_term("const"),
        tuple(vec![atom_term("x"), atom_term("y")]),
    ])]);
    assert_eq!(
        select_one_body(&reg, &tid, &owner, head3(), vec![], const_form),
        vec![list(vec![tuple(vec![atom_term("x"), atom_term("y")])])]
    );
}

#[test]
fn oracle_select_guard_list_construction_compares_values() {
    // OTP 29.0.5 (row {a,1,2}):
    //   [a] = ets:select(T, [{{'$1','$2','$3'}, [{'==',['$2'],[1]}], ['$1']}]).
    // The guard builds [1] from ['$2'] and compares to the literal [1].
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = list_ctor_table(&mut reg, &owner);

    let guard = tuple(vec![
        atom_term("=="),
        list(vec![atom_term("$2")]),
        list(vec![int(1)]),
    ]);
    let clause = tuple(vec![
        head3(),
        list(vec![guard]),
        list(vec![atom_term("$1")]),
    ]);
    let rows = term_to_list_vec(&reg.select(&tid, &owner, &list(vec![clause])).unwrap());
    assert_eq!(rows, vec![atom_term("a")]);
}

#[test]
fn oracle_select_body_list_with_bare_tuple_element_raises_badarg() {
    // OTP 29.0.5: body [[{'$1','$2'}]] -> error:badarg. The bare tuple inside
    // the list is rejected by dmc_list's recursive dmc_expr (tuples are
    // written {{ ... }}). DREAM must raise from select, not silently accept.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = list_ctor_table(&mut reg, &owner);

    let bare = list(vec![tuple(vec![atom_term("$1"), atom_term("$2")])]);
    let clause = tuple(vec![head3(), nil(), list(vec![bare])]);
    assert!(
        reg.select(&tid, &owner, &list(vec![clause])).is_err(),
        "a bare tuple inside a body list must raise badarg like OTP's dmc_list"
    );
}

#[test]
fn oracle_select_body_list_with_unbound_var_raises_badarg() {
    // OTP 29.0.5: body [['$5']] over a head binding $1..$3 -> error:badarg.
    // The unbound-var check must recurse into list elements.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = list_ctor_table(&mut reg, &owner);

    let unbound = list(vec![atom_term("$5")]);
    let clause = tuple(vec![head3(), nil(), list(vec![unbound])]);
    assert!(
        reg.select(&tid, &owner, &list(vec![clause])).is_err(),
        "an unbound variable inside a body list must raise badarg"
    );
}

// ---------------------------------------------------------------------------
// ets:match/3 + match/1 + match_object/3,1 -- paginated pattern match
//
// OTP 29.0.5 probe matrix (live-verified):
//   match/3(Tab, Pattern, Limit) -> {[Match], Cont} | '$end_of_table'
//   match/1(Cont)                -> next page | '$end_of_table'
//   Short last page embeds '$end_of_table' directly in the cont slot:
//     size 5, Limit 2 -> {[..2..],Cont}, {[..2..],Cont}, {[..1..],'$end_of_table'}
//   Full last page carries a real cont, next match/1 yields '$end_of_table':
//     size 4, Limit 2 -> {[..2..],Cont}, {[..2..],Cont}, then '$end_of_table'.
//   Limit >= size -> one page; no-match -> '$end_of_table' directly.
//   match/3 is select/3 with the '$$' result body; match_object/3 with '$_'.
//   OTP source: lib/stdlib/src/ets.erl match/3 (1397), match/1 (1389),
//   match_object/3 (1448), match_object/1 (1440).
// ---------------------------------------------------------------------------

// Public set table for the paginated-match tests.
fn set_pub_table(reg: &mut EtsRegistry, owner: &ErlPid, name: &str) -> Term {
    let opts = TableOptions {
        table_type: TableType::Set,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    reg.new_table(atom_term(name), opts, owner.clone())
        .unwrap()
        .to_term()
}

fn bag_table(reg: &mut EtsRegistry, owner: &ErlPid, name: &str) -> Term {
    let opts = TableOptions {
        table_type: TableType::Bag,
        access: AccessMode::Public,
        ..TableOptions::default()
    };
    reg.new_table(atom_term(name), opts, owner.clone())
        .unwrap()
        .to_term()
}

// Drive a full match/3 + match/1 fold over an ordered_set, collecting every
// binding-list page in traversal order. Mirrors drain_select but for match/1.
fn drain_match(reg: &EtsRegistry, first: Term) -> Vec<Term> {
    let mut acc = Vec::new();
    let mut cur = first;
    loop {
        match cur.view() {
            ReprView::Atom(a) if a.atom().as_str() == "$end_of_table" => break,
            ReprView::Tuple(elems) if elems.len() == 2 => {
                acc.extend(term_to_list_vec(&elems[0]));
                cur = reg.match_continue(&elems[1]).unwrap();
            }
            other => panic!("unexpected match result: {other:?}"),
        }
    }
    acc
}

#[test]
fn oracle_match3_paginates_ordered_set_short_last_page() {
    // OTP 29.0.5, ordered_set, 5 rows, Pattern {'$1','$2'}, Limit 2:
    //   {[[1,10],[2,20]], C1} = ets:match(T, {'$1','$2'}, 2),
    //   {[[3,30],[4,40]], C2} = ets:match(C1),
    //   {[[5,50]], '$end_of_table'} = ets:match(C2).
    // The third page is SHORT (1 < Limit), so the cont slot is '$end_of_table'.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "m");
    for i in 1i64..=5 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let pattern = tuple(vec![atom_term("$1"), atom_term("$2")]);

    let p1 = reg.match3(&tid, &owner, &pattern, &Term::int(2)).unwrap();
    let ReprView::Tuple(p1e) = p1.view() else {
        panic!("match/3 must return a 2-tuple, got {p1:?}");
    };
    assert_eq!(
        term_to_list_vec(&p1e[0]),
        vec![list(vec![int(1), int(10)]), list(vec![int(2), int(20)])],
        "page 1 is the first 2 binding lists in key order"
    );

    // Resume to the end; assert the short last page carries '$end_of_table'.
    let p2 = reg.match_continue(&p1e[1]).unwrap();
    let ReprView::Tuple(p2e) = p2.view() else {
        panic!("page 2 must be a 2-tuple");
    };
    let p3 = reg.match_continue(&p2e[1]).unwrap();
    let ReprView::Tuple(p3e) = p3.view() else {
        panic!("page 3 must be a 2-tuple");
    };
    assert_eq!(
        term_to_list_vec(&p3e[0]),
        vec![list(vec![int(5), int(50)])],
        "page 3 is the final short page"
    );
    assert_eq!(
        p3e[1],
        atom_term("$end_of_table"),
        "the short last page embeds '$end_of_table' in the cont slot, like OTP"
    );

    // Full drain yields all 5 binding lists in key order.
    let all = drain_match(&reg, p1);
    let expected: Vec<Term> = (1i64..=5)
        .map(|i| list(vec![int(i), int(i * 10)]))
        .collect();
    assert_eq!(all, expected);
}

#[test]
fn oracle_match3_full_last_page_then_end_of_table() {
    // OTP 29.0.5, size 4, Limit 2 (even split): the second page is FULL, so it
    // carries a real continuation; match/1 on it then yields '$end_of_table'.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "m4");
    for i in 1i64..=4 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let pattern = tuple(vec![atom_term("$1"), atom_term("$2")]);

    let p1 = reg.match3(&tid, &owner, &pattern, &Term::int(2)).unwrap();
    let ReprView::Tuple(p1e) = p1.view() else {
        panic!()
    };
    let p2 = reg.match_continue(&p1e[1]).unwrap();
    let ReprView::Tuple(p2e) = p2.view() else {
        panic!()
    };
    assert_eq!(
        term_to_list_vec(&p2e[0]),
        vec![list(vec![int(3), int(30)]), list(vec![int(4), int(40)])],
    );
    assert_ne!(
        p2e[1],
        atom_term("$end_of_table"),
        "a FULL last page carries a real continuation, not '$end_of_table'"
    );
    assert_eq!(
        reg.match_continue(&p2e[1]).unwrap(),
        atom_term("$end_of_table"),
        "match/1 on the full-page continuation yields '$end_of_table'"
    );
}

#[test]
fn oracle_match3_limit_ge_size_one_page() {
    // OTP 29.0.5: Limit >= size returns the whole table in one (short) page,
    // with '$end_of_table' in the cont slot.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "mge");
    for i in 1i64..=3 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let pattern = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let r = reg.match3(&tid, &owner, &pattern, &Term::int(10)).unwrap();
    let ReprView::Tuple(re) = r.view() else {
        panic!("must be a single page tuple");
    };
    assert_eq!(term_to_list_vec(&re[0]).len(), 3);
    assert_eq!(
        re[1],
        atom_term("$end_of_table"),
        "Limit >= size is a short page -> '$end_of_table' cont slot"
    );
}

#[test]
fn oracle_match3_no_match_returns_end_of_table() {
    // OTP 29.0.5: a pattern that matches nothing returns '$end_of_table'.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "mnm");
    reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
        .unwrap();
    let pattern = tuple(vec![atom_term("nope"), atom_term("$1")]);
    assert_eq!(
        reg.match3(&tid, &owner, &pattern, &Term::int(2)).unwrap(),
        atom_term("$end_of_table"),
    );
}

#[test]
fn oracle_match_object3_paginates_full_objects() {
    // OTP 29.0.5: match_object/3 pages full objects (not binding lists), same
    // continuation contract as match/3.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = ordered_set_table(&mut reg, &owner, "mo");
    for i in 1i64..=5 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let pattern = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let p1 = reg
        .match_object3(&tid, &owner, &pattern, &Term::int(2))
        .unwrap();
    let ReprView::Tuple(p1e) = p1.view() else {
        panic!()
    };
    assert_eq!(
        term_to_list_vec(&p1e[0]),
        vec![tuple(vec![int(1), int(10)]), tuple(vec![int(2), int(20)])],
        "match_object/3 pages return full objects"
    );
    // Drain via match_object_continue (shares the select/1 decoder).
    let mut acc = term_to_list_vec(&p1e[0]);
    let mut cur = reg.match_object_continue(&p1e[1]).unwrap();
    while let ReprView::Tuple(e) = cur.view() {
        if e.len() != 2 {
            break;
        }
        acc.extend(term_to_list_vec(&e[0]));
        cur = reg.match_object_continue(&e[1]).unwrap();
    }
    let expected: Vec<Term> = (1i64..=5)
        .map(|i| tuple(vec![int(i), int(i * 10)]))
        .collect();
    assert_eq!(acc, expected);
}

// ---------------------------------------------------------------------------
// ets:select_replace/2 -- atomic match-and-replace
//
// OTP 29.0.5 probe matrix (live-verified):
//   - Replace non-key field -> count of matched, objects updated.
//   - Change key            -> badarg, table UNCHANGED (atomic). The check is
//     static (db_match_keeps_key), so it fires even on an empty table.
//   - Non-tuple body result -> badarg (spec must build a tuple).
//   - '$_' body (whole obj) -> allowed.
//   - Different arity, same key -> allowed (only the KEY must be unchanged).
//   - bag table -> badarg (cause => table_type); duplicate_bag -> allowed.
//   - Key 1 -> 1.0 -> badarg (key compared exactly, not arithmetically).
//   - Guard filters; multi-clause sums counts.
//   OTP source: erl_db.c::ets_select_replace_2 (4185); db_match_keeps_key
//   (erl_db_util.c:1422) wired as on_match_validation in db_select_replace_*.
// ---------------------------------------------------------------------------

#[test]
fn oracle_select_replace_doubles_non_key_field() {
    // OTP 29.0.5:
    //   T=set, insert {1,10,name}..{5,50,name},
    //   MS=[{{'$1','$2','$3'},[],[{{'$1',{'*','$2',2}, '$3'}}]}],
    //   5 = ets:select_replace(T, MS),
    //   second field doubled, key + third field unchanged.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "sr");
    for i in 1i64..=5 {
        reg.insert(
            &tid,
            &owner,
            tuple(vec![int(i), int(i * 10), atom_term("name")]),
        )
        .unwrap();
    }
    // [{{'$1','$2','$3'}, [], [{{'$1', {'*','$2',2}, '$3'}}]}]
    let head = tuple(vec![atom_term("$1"), atom_term("$2"), atom_term("$3")]);
    let mul = tuple(vec![atom_term("*"), atom_term("$2"), int(2)]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), mul, atom_term("$3")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);

    let count = reg.select_replace(&tid, &owner, &spec).unwrap();
    assert_eq!(count, int(5), "all 5 objects replaced");

    // Verify the rows: second field doubled, key + third field intact.
    let mut rows = term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap());
    rows.sort_by_key(|t| match t.view() {
        ReprView::Tuple(e) => match e[0].view() {
            ReprView::Int(n) => n,
            _ => 0,
        },
        _ => 0,
    });
    let expected: Vec<Term> = (1i64..=5)
        .map(|i| tuple(vec![int(i), int(i * 20), atom_term("name")]))
        .collect();
    assert_eq!(rows, expected);
}

#[test]
fn oracle_select_replace_change_key_raises_badarg_and_leaves_table() {
    // OTP 29.0.5: a body that changes the key raises badarg WITHOUT updating
    // any object. Spec: [{{'$1','$2'},[],[{{ {'+','$1',100}, '$2'}}]}].
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srk");
    for i in 1i64..=3 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
            .unwrap();
    }
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let new_key = tuple(vec![atom_term("+"), atom_term("$1"), int(100)]);
    let body_tuple = tuple(vec![tuple(vec![new_key, atom_term("$2")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);

    assert!(
        reg.select_replace(&tid, &owner, &spec).is_err(),
        "a key-changing replacement must raise badarg"
    );
    // Table is unchanged (atomicity).
    let mut rows = term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap());
    rows.sort_by_key(|t| match t.view() {
        ReprView::Tuple(e) => match e[0].view() {
            ReprView::Int(n) => n,
            _ => 0,
        },
        _ => 0,
    });
    let expected: Vec<Term> = (1i64..=3)
        .map(|i| tuple(vec![int(i), int(i * 10)]))
        .collect();
    assert_eq!(rows, expected, "no object may be modified on badarg");
}

#[test]
fn oracle_select_replace_key_change_badarg_on_empty_table() {
    // OTP 29.0.5: the key-preservation check is STATIC (db_match_keeps_key), so
    // a key-changing spec raises badarg even against an empty table.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "sre");
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let new_key = tuple(vec![atom_term("+"), atom_term("$1"), int(1)]);
    let body_tuple = tuple(vec![tuple(vec![new_key, atom_term("$2")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert!(
        reg.select_replace(&tid, &owner, &spec).is_err(),
        "key-changing spec is badarg even on an empty table (static check)"
    );
}

#[test]
fn oracle_select_replace_key_change_by_float_representation_raises_badarg() {
    // OTP 29.0.5: select_replace's key-preservation check (db_match_keeps_key)
    // compares the body key against the head key EXACTLY (=:=, no numeric
    // coercion). A body that re-emits the key as a float literal `1.0` where
    // the head bound the integer `1` is therefore a key CHANGE (1 =/= 1.0),
    // even though `1 == 1.0` arithmetically -- so it raises badarg, and on a
    // set table too. Probed live on OTP 29.0.5:
    //   T=ets:new(t,[set]), ets:insert(T,{1,a}),
    //   catch ets:select_replace(T,[{{'$1','$2'},[],[{{1.0,'$2'}}]}]) -> badarg,
    //   ets:tab2list(T) -> [{1,a}].
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srf");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    // Body builds {1.0, '$2'} -- a float key where the head bound int 1.
    let body_tuple = tuple(vec![tuple(vec![Term::float(1.0), atom_term("$2")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert!(
        reg.select_replace(&tid, &owner, &spec).is_err(),
        "a float-vs-int key representation change is badarg (exact key compare)"
    );
    // Table is left untouched.
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![int(1), atom_term("a")])]
    );
}

#[test]
fn oracle_select_replace_key_preserving_empty_table_returns_zero() {
    // OTP 29.0.5: a key-preserving spec on an empty table returns 0.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srz");
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), atom_term("$2")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(0));
}

#[test]
fn oracle_select_replace_guard_filters_count() {
    // OTP 29.0.5: only rows passing the guard are replaced; count = matched.
    //   [{{'$1','$2'},[{'>','$1',3}],[{{'$1',999}}]}] over keys 1..5 -> count 2.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srg");
    for i in 1i64..=5 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(0)]))
            .unwrap();
    }
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let guard = tuple(vec![atom_term(">"), atom_term("$1"), int(3)]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), int(999)])]);
    let spec = list(vec![tuple(vec![
        head,
        list(vec![guard]),
        list(vec![body_tuple]),
    ])]);
    assert_eq!(
        reg.select_replace(&tid, &owner, &spec).unwrap(),
        int(2),
        "only keys 4 and 5 pass the guard"
    );
}

#[test]
fn oracle_select_replace_different_arity_allowed() {
    // OTP 29.0.5: the replacement need NOT keep the arity -- only the key.
    //   {1,a,b} -> {1,a} is allowed (count 1).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "sra");
    reg.insert(
        &tid,
        &owner,
        tuple(vec![int(1), atom_term("a"), atom_term("b")]),
    )
    .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2"), atom_term("$3")]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), atom_term("$2")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(1));
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![int(1), atom_term("a")])],
    );
}

#[test]
fn oracle_select_replace_whole_object_body_allowed() {
    // OTP 29.0.5: a '$_' body (return the whole object unchanged) keeps the key.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srw");
    reg.insert(&tid, &owner, tuple(vec![int(1), int(2)]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![atom_term("$_")])])]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(1));
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![int(1), int(2)])],
    );
}

#[test]
fn oracle_select_replace_bag_raises_badarg() {
    // OTP 29.0.5: bag tables are unsupported -> badarg (cause => table_type).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = bag_table(&mut reg, &owner, "srb");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), atom_term("z")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert!(
        reg.select_replace(&tid, &owner, &spec).is_err(),
        "bag table select_replace must raise badarg"
    );
}

#[test]
fn oracle_select_replace_duplicate_bag_allowed() {
    // OTP 29.0.5: duplicate_bag IS supported (only `bag` is rejected).
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = dup_bag_table(&mut reg, &owner, "srd");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("a")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), atom_term("z")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(1));
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![int(1), atom_term("z")])],
    );
}

#[test]
fn oracle_select_replace_exact_key_check_rejects_float_promotion() {
    // OTP 29.0.5: the key is compared EXACTLY, not arithmetically. A body that
    // re-emits the key as 1.0 where the head bound 1 raises badarg, because the
    // literal 1.0 is not syntactically equal to the bound '$1' (it is a
    // constant key that does not match). Spec:
    //   [{{'$1','$2'},[],[{{1.0,'$2'}}]}] over {1,x} -> badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srf");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("x")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let body_tuple = tuple(vec![tuple(vec![Term::float(1.0), atom_term("$2")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert!(
        reg.select_replace(&tid, &owner, &spec).is_err(),
        "a literal float key where the head bound an int must raise badarg"
    );
}

#[test]
fn oracle_select_replace_multi_clause_sums_counts() {
    // OTP 29.0.5: a multi-clause spec replaces per matching clause; the count
    // is the total replaced. Each clause must keep the key.
    //   [{{1,'$2'},[],[{{1,a}}]}, {{3,'$2'},[],[{{3,c}}]}] over keys 1..3 -> 2.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srm");
    for i in 1i64..=3 {
        reg.insert(&tid, &owner, tuple(vec![int(i), int(i)]))
            .unwrap();
    }
    let c1 = tuple(vec![
        tuple(vec![int(1), atom_term("$2")]),
        nil(),
        list(vec![tuple(vec![tuple(vec![int(1), atom_term("a")])])]),
    ]);
    let c2 = tuple(vec![
        tuple(vec![int(3), atom_term("$2")]),
        nil(),
        list(vec![tuple(vec![tuple(vec![int(3), atom_term("c")])])]),
    ]);
    let spec = list(vec![c1, c2]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(2));
}

#[test]
fn oracle_select_replace_const_body_same_key_allowed_diff_key_badarg() {
    // OTP 29.0.5: the {const, NewObj} body form keeps the key when NewObj's key
    // matches the head's, and is badarg otherwise.
    //   [{{1,'$2'},[],[{const,{1,new}}]}] -> count 1 ({1,new}).
    //   [{{1,'$2'},[],[{const,{2,new}}]}] -> badarg.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "src");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("old")]))
        .unwrap();
    let head = tuple(vec![int(1), atom_term("$2")]);
    let const_same = tuple(vec![
        atom_term("const"),
        tuple(vec![int(1), atom_term("new")]),
    ]);
    let spec_same = list(vec![tuple(vec![
        head.clone(),
        nil(),
        list(vec![const_same]),
    ])]);
    assert_eq!(
        reg.select_replace(&tid, &owner, &spec_same).unwrap(),
        int(1)
    );
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![int(1), atom_term("new")])],
    );

    let const_diff = tuple(vec![
        atom_term("const"),
        tuple(vec![int(2), atom_term("new")]),
    ]);
    let spec_diff = list(vec![tuple(vec![head, nil(), list(vec![const_diff])])]);
    assert!(
        reg.select_replace(&tid, &owner, &spec_diff).is_err(),
        "a {{const, NewObj}} body that changes the key must raise badarg"
    );
}

#[test]
fn oracle_select_replace_element_keypos_dollar_underscore_keeps_key() {
    // OTP 29.0.5: a body key of {element, KeyPos, '$_'} extracts the original
    // object's key, so the key is preserved.
    //   [{{'$1','$2'},[],[{{ {element,1,'$_'}, changed}}]}] -> count 1.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "sre1");
    reg.insert(&tid, &owner, tuple(vec![int(1), atom_term("old")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let elem_key = tuple(vec![atom_term("element"), int(1), atom_term("$_")]);
    let body_tuple = tuple(vec![tuple(vec![elem_key, atom_term("changed")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(1));
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![int(1), atom_term("changed")])],
    );
}

#[test]
fn oracle_select_replace_nested_tuple_key_preserved() {
    // OTP 29.0.5: a compound key (a tuple) is preserved when re-emitted via the
    // bound head variable.
    //   T={{a,b},v}, [{{'$1','$2'},[],[{{'$1',changed}}]}] -> count 1.
    let mut reg = new_registry();
    let owner = make_pid(1);
    let tid = set_pub_table(&mut reg, &owner, "srn");
    let key = tuple(vec![atom_term("a"), atom_term("b")]);
    reg.insert(&tid, &owner, tuple(vec![key.clone(), atom_term("v")]))
        .unwrap();
    let head = tuple(vec![atom_term("$1"), atom_term("$2")]);
    let body_tuple = tuple(vec![tuple(vec![atom_term("$1"), atom_term("changed")])]);
    let spec = list(vec![tuple(vec![head, nil(), list(vec![body_tuple])])]);
    assert_eq!(reg.select_replace(&tid, &owner, &spec).unwrap(), int(1));
    assert_eq!(
        term_to_list_vec(&reg.tab2list(&tid, &owner).unwrap()),
        vec![tuple(vec![key, atom_term("changed")])],
    );
}

// ---------------------------------------------------------------------------
// Oracle artifact binding
//
// The hand-written tests above are the executable spine; the committed
// `ets_oracle.toml` is their OTP-verified provenance record. This test parses
// the artifact so it cannot drift unnoticed: it pins the OTP version (catching
// a silent toolchain bump) and validates every entry is structurally complete.
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct OracleProvenance {
    otp_version: String,
}

#[derive(Debug, Deserialize)]
struct EtsOracleEntry {
    name: String,
    bif: String,
}

#[derive(Debug, Deserialize)]
struct EtsOracleFile {
    provenance: OracleProvenance,
    entries: Vec<EtsOracleEntry>,
}

#[test]
fn ets_oracle_artifact_matches() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracles/ets_oracle.toml");
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read oracle artifact {path}: {e}"));
    let oracle: EtsOracleFile = toml::from_str(&text)
        .unwrap_or_else(|e| panic!("failed to parse oracle artifact {path}: {e}"));

    // Pin the OTP version: a silent toolchain bump must fail loudly so the
    // oracle gets regenerated deliberately (ADR 0008, ecosystem-citizenship).
    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "ets oracle provenance otp_version drifted from the pinned OTP"
    );

    // Every entry must be structurally complete (a name and a bif tag).
    assert!(
        !oracle.entries.is_empty(),
        "ets oracle artifact must contain entries"
    );
    for entry in &oracle.entries {
        assert!(
            !entry.name.is_empty(),
            "every oracle entry must carry a name"
        );
        assert!(
            !entry.bif.is_empty(),
            "oracle entry {:?} must carry a bif tag",
            entry.name
        );
    }
}

// ===========================================================================
// EEP-54 error_info `cause` sub-key differential tests
// ===========================================================================
//
// OTP 29.0.5 attaches `#{cause => <Cause>, module => erl_stdlib_errors}` to the
// top stacktrace frame of a faulting `ets:*` BIF (where a cause applies), or
// `#{module => erl_stdlib_errors}` where no cause applies. The exact cause atom
// per condition was captured against the live OTP 29.0.5 oracle via
// `escript`-driven `try ... catch error:R:S` inspection of the top frame's
// 4th element; the OTP C source is `erts/emulator/beam/erl_db.c` (the `EXI_*`
// cause macros, lines 53-62).
//
// These tests assert the FULL `error_info` map (cause + module) that
// `EtsError::into_exception` stamps onto the exception's `top_frame_error_info`.
// The interpreter's BIF intercept honours that map verbatim, so the map built
// here is what a faulting ETS BIF ultimately surfaces.
//
// Cause table (verified against OTP 29.0.5):
//   bad/nonexistent table id          -> cause `id`
//   protected/private access violation -> cause `access`
//   named_table duplicate              -> cause `already_exists`
//   lookup_element/3, update_counter/3 absent key -> cause `badkey`
//   update_counter on bag/duplicate_bag -> cause `table_type`
//   update_*/3 position == keypos       -> cause `keypos`
//   update_*/3 position out of range    -> cause `position`
//   give_away/3 to the current owner    -> cause `owner`
//   give_away/3 from a non-owner        -> cause `not_owner`
//   lookup_element/3 position out of range -> NO cause (just module)
//   update_element/3 on bag             -> NO cause (just module)
//   bad option list / match-spec / non-tuple insert -> NO cause (just module)
mod error_info_cause {
    use super::*;
    use dreamvm_ets::EtsCause;

    fn set_table(reg: &mut EtsRegistry, owner: &ErlPid, name: &str) -> Term {
        let opts = TableOptions {
            table_type: TableType::Set,
            access: AccessMode::Public,
            ..TableOptions::default()
        };
        reg.new_table(atom_term(name), opts, owner.clone())
            .unwrap()
            .to_term()
    }

    /// The `error_info` map OTP attaches for a given cause: `#{cause => C,
    /// module => erl_stdlib_errors}`.
    fn map_with_cause(cause: &str) -> Term {
        Term::map_from_pairs(vec![
            (atom_term("cause"), atom_term(cause)),
            (atom_term("module"), atom_term("erl_stdlib_errors")),
        ])
    }

    /// The `error_info` map OTP attaches when no cause applies:
    /// `#{module => erl_stdlib_errors}`.
    fn map_no_cause() -> Term {
        Term::map_from_pairs(vec![(atom_term("module"), atom_term("erl_stdlib_errors"))])
    }

    /// Extract the `top_frame_error_info` map an `EtsError` produces.
    fn error_info_of(err: EtsError) -> Term {
        let exc = err.into_exception();
        *exc.top_frame_error_info
            .expect("ETS errors must carry a top-frame error_info map")
    }

    // --- The EtsError -> error_info map mapping (unit level) ----------------

    #[test]
    fn cause_atom_strings_match_otp() {
        assert_eq!(EtsCause::Id.as_atom_str(), "id");
        assert_eq!(EtsCause::Access.as_atom_str(), "access");
        assert_eq!(EtsCause::TableType.as_atom_str(), "table_type");
        assert_eq!(EtsCause::BadKey.as_atom_str(), "badkey");
        assert_eq!(EtsCause::KeyPos.as_atom_str(), "keypos");
        assert_eq!(EtsCause::Position.as_atom_str(), "position");
        assert_eq!(EtsCause::Owner.as_atom_str(), "owner");
        assert_eq!(EtsCause::NotOwner.as_atom_str(), "not_owner");
        assert_eq!(EtsCause::AlreadyExists.as_atom_str(), "already_exists");
    }

    #[test]
    fn no_such_table_error_info_has_cause_id() {
        assert_eq!(error_info_of(EtsError::NoSuchTable), map_with_cause("id"));
    }

    #[test]
    fn access_denied_error_info_has_cause_access() {
        assert_eq!(
            error_info_of(EtsError::AccessDenied),
            map_with_cause("access")
        );
    }

    #[test]
    fn already_exists_error_info_has_cause_already_exists() {
        assert_eq!(
            error_info_of(EtsError::AlreadyExists),
            map_with_cause("already_exists")
        );
    }

    #[test]
    fn bad_key_error_info_has_cause_badkey() {
        assert_eq!(error_info_of(EtsError::BadKey), map_with_cause("badkey"));
    }

    #[test]
    fn wrong_table_type_error_info_has_cause_table_type() {
        assert_eq!(
            error_info_of(EtsError::WrongTableType),
            map_with_cause("table_type")
        );
    }

    #[test]
    fn keypos_error_info_has_cause_keypos() {
        assert_eq!(error_info_of(EtsError::KeyPos), map_with_cause("keypos"));
    }

    #[test]
    fn bad_position_error_info_has_cause_position() {
        assert_eq!(
            error_info_of(EtsError::BadPosition),
            map_with_cause("position")
        );
    }

    #[test]
    fn owner_error_info_has_cause_owner() {
        assert_eq!(error_info_of(EtsError::Owner), map_with_cause("owner"));
    }

    #[test]
    fn not_owner_error_info_has_cause_not_owner() {
        assert_eq!(
            error_info_of(EtsError::NotOwner),
            map_with_cause("not_owner")
        );
    }

    #[test]
    fn no_cause_errors_carry_module_only() {
        // Generic badarg paths emit just `#{module => erl_stdlib_errors}`.
        for err in [
            EtsError::BadArg,
            EtsError::BadKeyPos,
            EtsError::NotATuple,
            EtsError::ElementNotFound,
        ] {
            assert_eq!(
                error_info_of(err.clone()),
                map_no_cause(),
                "{err:?} must carry module-only error_info (no cause)"
            );
        }
    }

    #[test]
    fn system_limit_error_info_carries_module_only() {
        // `ets:new/2` over the table cap is `error:system_limit`, no cause.
        assert_eq!(error_info_of(EtsError::SystemLimit), map_no_cause());
    }

    // --- The registry call paths (real fault sites) ------------------------

    #[test]
    fn lookup_on_missing_table_has_cause_id() {
        let reg = new_registry();
        let owner = make_pid(1);
        let err = reg
            .lookup(&atom_term("no_such_tab"), &owner, int(1))
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("id"));
    }

    #[test]
    fn lookup_element_missing_key_has_cause_badkey() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        let err = reg.lookup_element(&tid, &owner, int(99), 1).unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("badkey"));
    }

    #[test]
    fn lookup_element_out_of_range_pos_has_no_cause() {
        // OTP: position past tuple arity -> badarg with NO cause.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        let err = reg.lookup_element(&tid, &owner, int(1), 5).unwrap_err();
        assert_eq!(error_info_of(err), map_no_cause());
    }

    #[test]
    fn update_counter_missing_key_has_cause_badkey() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        let err = reg
            .update_counter(&tid, &owner, int(99), &int(1), None)
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("badkey"));
    }

    #[test]
    fn update_counter_on_bag_has_cause_table_type() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = bag_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        let err = reg
            .update_counter(&tid, &owner, int(1), &int(1), None)
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("table_type"));
    }

    #[test]
    fn update_counter_position_is_keypos_has_cause_keypos() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        // {Pos=1, Incr=5}: position 1 is the keypos.
        let upop = tuple(vec![int(1), int(5)]);
        let err = reg
            .update_counter(&tid, &owner, int(1), &upop, None)
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("keypos"));
    }

    #[test]
    fn update_counter_position_out_of_range_has_cause_position() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        // {Pos=9, Incr=5}: position 9 is past the tuple arity (2).
        let upop = tuple(vec![int(9), int(5)]);
        let err = reg
            .update_counter(&tid, &owner, int(1), &upop, None)
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("position"));
    }

    #[test]
    fn update_element_position_is_keypos_has_cause_keypos() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        let pv = tuple(vec![int(1), int(99)]); // pos 1 == keypos
        let err = reg.update_element(&tid, &owner, int(1), &pv).unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("keypos"));
    }

    #[test]
    fn update_element_position_out_of_range_has_cause_position() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        let pv = tuple(vec![int(9), int(99)]); // pos 9 > arity 2
        let err = reg.update_element(&tid, &owner, int(1), &pv).unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("position"));
    }

    #[test]
    fn update_element_on_bag_has_no_cause() {
        // OTP: update_element on a bag is a plain badarg with NO cause
        // (unlike update_counter, which uses `table_type`).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = bag_table(&mut reg, &owner, "t");
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        let pv = tuple(vec![int(2), int(99)]);
        let err = reg.update_element(&tid, &owner, int(1), &pv).unwrap_err();
        assert_eq!(error_info_of(err), map_no_cause());
    }

    #[test]
    fn give_away_to_current_owner_has_cause_owner() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = set_table(&mut reg, &owner, "t");
        // Give the table to its own owner.
        let err = reg
            .give_away(&tid, &owner, owner.clone(), atom_term("data"))
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("owner"));
    }

    #[test]
    fn give_away_from_non_owner_has_cause_not_owner() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let tid = set_table(&mut reg, &owner, "t");
        let err = reg
            .give_away(&tid, &other, make_pid(3), atom_term("data"))
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("not_owner"));
    }

    #[test]
    fn named_table_duplicate_has_cause_already_exists() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let opts = TableOptions {
            named_table: true,
            access: AccessMode::Public,
            ..TableOptions::default()
        };
        reg.new_table(atom_term("dup"), opts.clone(), owner.clone())
            .unwrap();
        let err = reg
            .new_table(atom_term("dup"), opts, owner.clone())
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("already_exists"));
    }

    #[test]
    fn protected_table_write_from_non_owner_has_cause_access() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let opts = TableOptions {
            table_type: TableType::Set,
            access: AccessMode::Protected,
            ..TableOptions::default()
        };
        let tid = reg
            .new_table(atom_term("t"), opts, owner.clone())
            .unwrap()
            .to_term();
        let err = reg
            .insert(&tid, &other, tuple(vec![int(1), int(2)]))
            .unwrap_err();
        assert_eq!(error_info_of(err), map_with_cause("access"));
    }
}
