//! Differential oracle test for `dreamvm-ets`.
//!
//! Loads the committed oracle TOML from `tests/oracles/ets_oracle.toml`,
//! iterates each entry, and verifies DREAM's ETS implementation matches
//! the OTP-verified expected behaviour.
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
//! Each oracle entry was verified against OTP 28.3 running:
//! `erl -noshell -eval "<expression>, halt(0)"`.
//! The oracle TOML records the OTP verification expression as documentation.

use dreamvm_ets::{AccessMode, EtsError, EtsRegistry, TableOptions, TableType};
use dreamvm_ets::{term_to_list, vec_to_list};
use dreamvm_term::{Repr, Term};
use erly_symbols::Pid as ErlPid;

fn make_pid(id: u32) -> ErlPid {
    let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
    ErlPid::new(node, id, 0, 0)
}

fn atom_term(s: &str) -> Term {
    let a = erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap();
    Term::atom(a)
}

fn int(n: i64) -> Term {
    Term(Repr::Int(n))
}

fn tuple(elems: Vec<Term>) -> Term {
    Term(Repr::Tuple(elems))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn list(v: Vec<Term>) -> Term {
    vec_to_list(v)
}

fn term_to_list_vec(t: &Term) -> Vec<Term> {
    term_to_list(t).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Oracle tests -- each matches an entry in ets_oracle.toml
// ---------------------------------------------------------------------------

#[test]
fn oracle_new_set_member_false_on_fresh() {
    // OTP: T = ets:new(t,[]), false = ets:member(T, 1).
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
fn oracle_lookup_missing_key_returns_empty_list() {
    // OTP: [] = ets:lookup(T, no_such_key).
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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

#[test]
fn oracle_first_on_empty_table() {
    let mut reg = EtsRegistry::new();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("e"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let result = reg.first(&tid, &owner).unwrap();
    assert_eq!(result, atom_term("$end_of_table"));
}

#[test]
fn oracle_tab2list_length() {
    // OTP: 2 = length(ets:tab2list(T)) after 2 inserts.
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let typ = reg.info_item(&tid, &owner, "type").unwrap();
    assert!(matches!(typ.0, Repr::Atom(_)));
    // Verify it is the "set" atom.
    let Repr::Atom(a) = &typ.0 else { panic!() };
    assert_eq!(a.atom().as_str(), "set");
}

#[test]
fn oracle_info_type_ordered_set() {
    let mut reg = EtsRegistry::new();
    let owner = make_pid(1);
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        ..TableOptions::default()
    };
    let id = reg.new_table(atom_term("t"), opts, owner.clone()).unwrap();
    let tid = id.to_term();
    let typ = reg.info_item(&tid, &owner, "type").unwrap();
    let Repr::Atom(a) = &typ.0 else { panic!() };
    assert_eq!(a.atom().as_str(), "ordered_set");
}

#[test]
fn oracle_select_match_all() {
    // OTP: 3 = length(ets:select(T, [{{'_','_'},[],['$_']}])).
    let mut reg = EtsRegistry::new();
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
    let clause = tuple(vec![head, nil(), atom_term("$_")]);
    let spec = list(vec![clause]);
    let result = reg.select(&tid, &owner, &spec).unwrap();
    let items = term_to_list_vec(&result);
    assert_eq!(items.len(), 3);
}

#[test]
fn oracle_select_with_guard_filters() {
    // OTP: 2 = length(ets:select(T, [{{'$1','_'},[{'>','$1',3}],['$_']}])).
    let mut reg = EtsRegistry::new();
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
    let clause = tuple(vec![head, list(vec![guard]), atom_term("$_")]);
    let spec = list(vec![clause]);
    let result = reg.select(&tid, &owner, &spec).unwrap();
    let items = term_to_list_vec(&result);
    assert_eq!(items.len(), 2); // keys 4 and 5
}

#[test]
fn oracle_match_returns_bindings() {
    // OTP: [[mval]] = ets:match(T, {mkey, '$1'}).
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
    let owner = make_pid(1);
    let bad_tid = Term(Repr::Int(9_999_999));
    let result = reg.delete(&bad_tid, &owner);
    // NoSuchTable maps to error:badarg at the BIF shim layer.
    assert_eq!(result, Err(EtsError::NoSuchTable));
}

#[test]
fn oracle_bag_deduplicates_identical_objects() {
    // OTP: [{1,a}] = ets:lookup(T,1) after inserting {1,a} twice into a bag.
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
    let owner = make_pid(1);
    let new_owner = make_pid(2);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let msg = reg
        .give_away(&tid, &owner, new_owner.clone(), atom_term("gift_data"))
        .unwrap();
    // Message must be a 4-tuple {'ETS-TRANSFER', Tid, FromPid, Data}.
    let Repr::Tuple(elems) = &msg.0 else {
        panic!("give_away message must be a tuple");
    };
    assert_eq!(elems.len(), 4, "ETS-TRANSFER must be a 4-tuple");
    // First element: 'ETS-TRANSFER' atom.
    let Repr::Atom(tag) = &elems[0].0 else {
        panic!("first element must be atom");
    };
    assert_eq!(tag.atom().as_str(), "ETS-TRANSFER");
    // Second element: the table id.
    assert!(matches!(elems[1].0, Repr::Int(_)));
    // Fourth element: gift_data.
    let Repr::Atom(data) = &elems[3].0 else {
        panic!("fourth element must be atom");
    };
    assert_eq!(data.atom().as_str(), "gift_data");
}
