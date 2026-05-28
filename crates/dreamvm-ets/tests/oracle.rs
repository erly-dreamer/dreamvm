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

use dreamvm_bif_traits::BifProcess;
use dreamvm_ets::{AccessMode, EtsError, EtsRegistry, TableOptions, TableType};
use dreamvm_ets::{term_to_list, vec_to_list};
use dreamvm_term::{Repr, Term};
use erly_symbols::Pid as ErlPid;
use num_bigint::BigInt as NumBigInt;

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

/// Construct a `Term` from a `num_bigint::BigInt`, using the eager-demote
/// invariant (demotes to `Repr::Int` when value fits in i64).
fn bigint(n: NumBigInt) -> Term {
    Term::bigint(n)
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
    fn set_exception(&mut self, _exc: dreamvm_error::Exception) {}
    fn charge_reductions(&mut self, _cost: u32) {}
    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        args: &[Term],
        _ctx: Option<&mut dyn dreamvm_bif_traits::BifCtx>,
    ) -> Result<Term, dreamvm_error::Exception> {
        // args[0] = {Key, Value}; args[1] = Acc (Int).
        let val = match &args[0].0 {
            Repr::Tuple(elems) => match elems.get(1) {
                Some(t) => match t.0 {
                    Repr::Int(n) => n,
                    _ => 0,
                },
                None => 0,
            },
            _ => 0,
        };
        let acc = match args[1].0 {
            Repr::Int(n) => n,
            _ => 0,
        };
        Ok(Term(Repr::Int(acc + val)))
    }
}

#[test]
fn oracle_lookup_element_4_returns_default_on_missing_key() {
    // OTP: ets:lookup_element(T, 99, 1, fallback) = fallback when 99 absent.
    // Source: erts/emulator/beam/erl_db.c::ets_lookup_element_4 (line 2972);
    // DB_ERROR_BADKEY branch returns Default.
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
    let mut reg = EtsRegistry::new();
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
fn oracle_foldl_sums_values() {
    // OTP: 60 = ets:foldl(fun({_,V},Acc) -> Acc+V end, 0, T)
    //           after inserting {1,10},{2,20},{3,30}.
    // Source: lib/stdlib/src/ets.erl::foldl/3 (line 2487).
    let mut reg = EtsRegistry::new();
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
    let result = reg
        .foldl(&mut proc, None, &tid, &owner, &fun_term, int(0))
        .unwrap();
    assert_eq!(result, int(60));
}

#[test]
fn oracle_foldl_empty_table_returns_acc0() {
    // OTP: seed = ets:foldl(fun(_, A) -> A end, seed, T) on empty table.
    let mut reg = EtsRegistry::new();
    let owner = make_pid(1);
    let id = reg
        .new_table(atom_term("t"), TableOptions::default(), owner.clone())
        .unwrap();
    let tid = id.to_term();
    let mut proc = SumFoldProcess;
    let result = reg
        .foldl(&mut proc, None, &tid, &owner, &nil(), atom_term("seed"))
        .unwrap();
    assert_eq!(result, atom_term("seed"));
}

#[test]
fn oracle_foldr_sums_values() {
    // OTP: 20 = ets:foldr(fun({_,V},Acc) -> Acc+V end, 0, T)
    //           after inserting {1,5},{2,15}.
    // Source: lib/stdlib/src/ets.erl::foldr/3 (line 2529).
    let mut reg = EtsRegistry::new();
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
    let result = reg
        .foldr(&mut proc, None, &tid, &owner, &nil(), int(0))
        .unwrap();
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
    // Verified against OTP 28.3.
    // Source: db_add_counter (erl_db_util.c lines 3206-3251) uses bignum
    // arithmetic; there is no wrapping.
    let mut reg = EtsRegistry::new();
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
    // Verified against OTP 28.3.
    // Source: do_update_counter line 1576: `if (is_big(incr))` is valid.
    let mut reg = EtsRegistry::new();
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
    // Verified against OTP 28.3.
    // Source: do_update_counter line 1594: `if (is_big(oldcnt))` is valid.
    let mut reg = EtsRegistry::new();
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
    // Verified against OTP 28.3.
    // Source: do_update_counter lines 1643-1649: CMP(newcnt, threshold) > 0.
    let mut reg = EtsRegistry::new();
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
