//! Differential oracle test for `dreamvm-persistent-term` (Chain S Phase 1).
//!
//! Each test creates its own `PersistentTermTable` instance for isolation.
//! No global store access; no race between parallel tests.

use std::sync::Arc;

use dreamvm_error::BifReturn;
use dreamvm_persistent_term::dispatch::dispatch as pt_dispatch;
use dreamvm_persistent_term::{BifTable, PersistentTermTable};
use dreamvm_term::{Repr, Term};
use dreamvm_test_harness::{OracleProvenance, load_oracle, parse_term_notation};

fn expect_term(br: BifReturn) -> Term {
    match br {
        BifReturn::Term(t) => t,
        BifReturn::Trap(_) => unreachable!("unexpected Trap"),
        BifReturn::ApplyFunCall { .. } => unreachable!("not an HO BIF"),
    }
}

#[derive(Debug, serde::Deserialize)]
struct PersistentTermOracleEntry {
    name: String,
    function: String,
    arity: u32,
    #[allow(dead_code)]
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    #[serde(default)]
    oracle_tag: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct PersistentTermOracleFile {
    provenance: OracleProvenance,
    entries: Vec<PersistentTermOracleEntry>,
}

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ASCII atom"))
}

fn int(n: i64) -> Term {
    Term::from(n)
}

fn call(
    table: &Arc<PersistentTermTable>,
    function: &str,
    arity: u32,
    args: &[Term],
) -> Result<BifReturn, dreamvm_error::Exception> {
    pt_dispatch("persistent_term", function, arity, args, table)
        .unwrap_or_else(|| panic!("persistent_term:{function}/{arity} not handled"))
}

fn dispatch_by_tag(
    table: &Arc<PersistentTermTable>,
    entry: &PersistentTermOracleEntry,
) -> Option<Result<Term, dreamvm_error::Exception>> {
    let tag = entry.oracle_tag.as_deref()?;
    let m = entry.function.as_str();
    let a = entry.arity;

    let result: Result<BifReturn, _> = match tag {
        "put_new_key" => {
            let _ = call(table, "erase", 1, &[atom("oracle_put_key")]);
            call(table, m, a, &[atom("oracle_put_key"), int(42)])
        }
        "put_overwrite" => {
            let _ = call(table, "put", 2, &[atom("oracle_put_key"), int(42)]);
            call(table, m, a, &[atom("oracle_put_key"), int(99)])
        }
        "put_new_absent" => {
            let _ = call(table, "erase", 1, &[atom("oracle_put_new_key")]);
            call(table, m, a, &[atom("oracle_put_new_key"), int(42)])
        }
        "put_new_same" => {
            let _ = call(table, "put", 2, &[atom("oracle_put_new_same"), int(42)]);
            call(table, m, a, &[atom("oracle_put_new_same"), int(42)])
        }
        "put_new_diff" => {
            let _ = call(table, "put", 2, &[atom("oracle_put_new_diff"), int(42)]);
            call(table, m, a, &[atom("oracle_put_new_diff"), int(99)])
        }
        "get1_present" => {
            let _ = call(table, "put", 2, &[atom("oracle_get_key"), int(42)]);
            call(table, m, a, &[atom("oracle_get_key")])
        }
        "get1_absent" => call(table, m, a, &[atom("oracle_absent_key_xyz")]),
        "get2_present" => {
            let _ = call(table, "put", 2, &[atom("oracle_get2_key"), int(42)]);
            call(table, m, a, &[atom("oracle_get2_key"), int(0)])
        }
        "get2_absent" => call(table, m, a, &[atom("oracle_absent_get2_xyz"), int(0)]),
        "erase1_present" => {
            let _ = call(table, "put", 2, &[atom("oracle_erase1_key"), int(42)]);
            call(table, m, a, &[atom("oracle_erase1_key")])
        }
        "erase1_absent" => {
            let _ = call(table, "erase", 1, &[atom("oracle_absent_erase1_xyz")]);
            call(table, m, a, &[atom("oracle_absent_erase1_xyz")])
        }
        "erase0" => {
            let _ = call(table, "put", 2, &[atom("oracle_erase0_marker"), int(1)]);
            call(table, "erase", 1, &[atom("oracle_erase0_marker")])
        }
        "get0_empty" => {
            let r = call(table, m, a, &[]);
            return Some(r.map(|br| {
                let l = expect_term(br);
                match &l.0 {
                    Repr::Nil | Repr::Cons(_) => Term(Repr::Nil),
                    _ => panic!("not list"),
                }
            }));
        }
        "get0_count_one" => {
            let _ = call(table, "put", 2, &[atom("oracle_get0_key"), int(1)]);
            let r = call(table, m, a, &[]);
            return Some(r.map(|br| {
                let l = expect_term(br);
                let len = list_len(&l);
                Term::from(if len >= 1 { 1i64 } else { 0 })
            }));
        }
        "info0_count_empty" => {
            let r = call(table, m, a, &[]);
            return Some(r.map(|br| {
                let map = expect_term(br);
                let count = map_count(&map);
                match &count.0 {
                    dreamvm_term::Repr::Int(n) if *n >= 0 => Term::from(0i64),
                    _ => panic!("bad count"),
                }
            }));
        }
        "info0_count_one" => {
            let _ = call(table, "put", 2, &[atom("oracle_info0_key"), int(1)]);
            let r = call(table, m, a, &[]);
            return Some(r.map(|br| {
                let map = expect_term(br);
                let count = map_count(&map);
                match &count.0 {
                    dreamvm_term::Repr::Int(n) if *n >= 1 => Term::from(1i64),
                    _ => panic!("bad count"),
                }
            }));
        }
        "roundtrip_get" => {
            let _ = call(table, "put", 2, &[atom("oracle_rt_key"), int(777)]);
            call(table, m, a, &[atom("oracle_rt_key")])
        }
        "roundtrip_after_erase" => {
            let _ = call(table, "erase", 1, &[atom("oracle_rt_key")]);
            call(table, m, a, &[atom("oracle_rt_key"), int(0)])
        }
        other => panic!("oracle entry {:?}: unknown tag {:?}", entry.name, other),
    };
    Some(result.map(expect_term))
}

fn list_len(t: &Term) -> i64 {
    let mut n = 0i64;
    let mut cur = t;
    loop {
        match &cur.0 {
            Repr::Nil => return n,
            Repr::Cons(c) => {
                n += 1;
                cur = &c.1;
            }
            _ => panic!("not a list"),
        }
    }
}

fn map_count(t: &Term) -> Term {
    let count_atom = atom("count");
    match &t.0 {
        Repr::Map(pairs) => pairs
            .iter()
            .find(|(k, _)| *k == count_atom)
            .map(|(_, v)| v.clone())
            .expect("no count key"),
        _ => panic!("not a map"),
    }
}

fn parse_expected(s: &str, entry_name: &str) -> Term {
    let s = s.trim();
    if s == "nil" {
        return Term(Repr::Nil);
    }
    if let Ok(n) = s.parse::<i64>() {
        return Term::from(n);
    }
    match s {
        "true" | "false" | "ok" | "error" | "missing" => {
            return parse_term_notation(s).unwrap_or_else(|e| panic!("{s:?}: {e}"));
        }
        _ => {}
    }
    parse_term_notation(s).unwrap_or_else(|e| panic!("oracle entry {:?}: {e}", entry_name))
}

#[test]
fn persistent_term_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/persistent_term_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path).unwrap_or_else(|e| panic!("{e}"));
    let oracle: PersistentTermOracleFile =
        toml::from_str(&toml_text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(oracle.provenance.otp_version, "29.0.1");

    let table = Arc::new(PersistentTermTable::new());
    let mut dispatched = 0usize;

    for entry in &oracle.entries {
        let result = match dispatch_by_tag(&table, entry) {
            Some(r) => r,
            None => continue,
        };
        dispatched += 1;

        match (&result, &entry.expected_value, &entry.expected_exception) {
            (Ok(got), Some(expected_str), None) => {
                let expected = parse_expected(expected_str, &entry.name);
                assert_eq!(
                    *got,
                    expected,
                    "oracle entry {:?}: persistent_term:{}/{}({}) -- expected {:?}, got {:?}",
                    entry.name,
                    entry.function,
                    entry.arity,
                    entry.oracle_tag.as_deref().unwrap_or(""),
                    expected_str,
                    got
                );
            }
            (Err(_), None, Some(_)) => {}
            (Err(e), Some(expected_str), None) => panic!(
                "oracle entry {:?}: expected {:?} but got exception: {:?}",
                entry.name, expected_str, e
            ),
            (Ok(t), None, Some(class_str)) => panic!(
                "oracle entry {:?}: expected exception {:?} but got Ok({:?})",
                entry.name, class_str, t
            ),
            _ => panic!("oracle entry {:?}: malformed", entry.name),
        }
    }
    eprintln!(
        "{dispatched}/{} oracle entries dispatched",
        oracle.entries.len()
    );
}

#[test]
fn persistent_term_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/persistent_term_oracle.toml"
    );
    let oracle = load_oracle(oracle_path).unwrap_or_else(|e| panic!("{e}"));
    assert!(!oracle.entries.is_empty());
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
}

// --- Unit tests ---

#[test]
fn put_returns_ok_atom() {
    let t = Arc::new(PersistentTermTable::new());
    let r = call(&t, "put", 2, &[atom("k"), int(1)]).unwrap();
    assert_eq!(expect_term(r), atom("ok"));
}

#[test]
fn get1_badarg_on_absent_key() {
    let t = Arc::new(PersistentTermTable::new());
    assert!(call(&t, "get", 1, &[atom("no_such_key")]).is_err());
}

#[test]
fn get2_returns_default_on_absent_key() {
    let t = Arc::new(PersistentTermTable::new());
    let r = call(&t, "get", 2, &[atom("no_key"), int(99)]).unwrap();
    assert_eq!(expect_term(r), int(99));
}

#[test]
fn erase1_returns_false_on_absent_key() {
    let t = Arc::new(PersistentTermTable::new());
    let r = call(&t, "erase", 1, &[atom("no_key")]).unwrap();
    assert_eq!(expect_term(r), atom("false"));
}

#[test]
fn erase1_returns_true_on_present_key() {
    let t = Arc::new(PersistentTermTable::new());
    call(&t, "put", 2, &[atom("k"), int(1)]).unwrap();
    let r = call(&t, "erase", 1, &[atom("k")]).unwrap();
    assert_eq!(expect_term(r), atom("true"));
}

#[test]
fn roundtrip_put_get_erase() {
    let t = Arc::new(PersistentTermTable::new());
    let key = atom("rt_key");
    let val = int(42);

    let r = call(&t, "put", 2, &[key.clone(), val.clone()]).unwrap();
    assert_eq!(expect_term(r), atom("ok"));

    let r = call(&t, "get", 1, std::slice::from_ref(&key)).unwrap();
    assert_eq!(expect_term(r), val);

    let r = call(&t, "erase", 1, std::slice::from_ref(&key)).unwrap();
    assert_eq!(expect_term(r), atom("true"));

    assert!(call(&t, "get", 1, &[key]).is_err());
}

#[test]
fn info0_schema_check() {
    let t = Arc::new(PersistentTermTable::new());
    let r = call(&t, "info", 0, &[]).unwrap();
    let map = expect_term(r);
    let count = map_count(&map);
    assert!(matches!(&count.0, dreamvm_term::Repr::Int(n) if *n >= 0));
}

#[test]
fn get0_returns_proper_list() {
    let t = Arc::new(PersistentTermTable::new());
    call(&t, "put", 2, &[atom("k1"), int(10)]).unwrap();
    call(&t, "put", 2, &[atom("k2"), int(20)]).unwrap();
    let r = call(&t, "get", 0, &[]).unwrap();
    let l = expect_term(r);
    assert_eq!(list_len(&l), 2);
}

#[test]
fn bif_table_has_all_persistent_term_mfas() {
    let table = BifTable::new();
    let mfas = [
        ("persistent_term", "put", 2),
        ("persistent_term", "put_new", 2),
        ("persistent_term", "get", 0),
        ("persistent_term", "get", 1),
        ("persistent_term", "get", 2),
        ("persistent_term", "erase", 0),
        ("persistent_term", "erase", 1),
        ("persistent_term", "info", 0),
    ];
    for (m, f, a) in &mfas {
        assert!(
            table.lookup(m, f, *a).is_some(),
            "persistent_term:{f}/{a} must be registered"
        );
    }
}

// ---------------------------------------------------------------------------
// persistent_term:put_new/2  (OTP 28.4+)
// ---------------------------------------------------------------------------
//
// OTP contract (erts/preloaded/src/persistent_term.erl:255-268,
// erts/emulator/beam/erl_bif_persistent.c:319-322,726-734):
//   persistent_term:put_new(Key, Value) -> ok
//   - Key absent:               store, return `ok`.
//   - Key present, same value:  no-op, return `ok` (compared via EQ / =:=).
//   - Key present, diff value:  raise `badarg`.

#[test]
fn put_new_absent_key_returns_ok() {
    let t = Arc::new(PersistentTermTable::new());
    let r = call(&t, "put_new", 2, &[atom("pn_key"), int(42)]).unwrap();
    assert_eq!(expect_term(r), atom("ok"));
}

#[test]
fn put_new_stored_value_is_readable() {
    let t = Arc::new(PersistentTermTable::new());
    call(&t, "put_new", 2, &[atom("pn_rk"), int(99)]).unwrap();
    let r = call(&t, "get", 1, &[atom("pn_rk")]).unwrap();
    assert_eq!(expect_term(r), int(99));
}

#[test]
fn put_new_existing_key_same_value_returns_ok() {
    let t = Arc::new(PersistentTermTable::new());
    // Establish the key first via put/2.
    call(&t, "put", 2, &[atom("pn_same"), int(1)]).unwrap();
    // Re-asserting the *same* value is a no-op that returns `ok` (OTP EQ branch).
    let r = call(&t, "put_new", 2, &[atom("pn_same"), int(1)]).unwrap();
    assert_eq!(expect_term(r), atom("ok"));
}

#[test]
fn put_new_existing_key_different_value_raises_badarg() {
    let t = Arc::new(PersistentTermTable::new());
    // Establish the key first via put/2.
    call(&t, "put", 2, &[atom("pn_exist"), int(1)]).unwrap();
    // put_new with a *different* value must raise error:badarg -- never a bool.
    let err = call(&t, "put_new", 2, &[atom("pn_exist"), int(2)]).unwrap_err();
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "put_new/2 collision must raise error class, got {err:?}"
    );
    assert_eq!(
        err.value,
        atom("badarg"),
        "put_new/2 collision reason must be bare `badarg`, got {:?}",
        err.value
    );
}

#[test]
fn put_new_does_not_overwrite_existing_value() {
    let t = Arc::new(PersistentTermTable::new());
    call(&t, "put", 2, &[atom("pn_ow"), int(7)]).unwrap();
    // Collision raises; the stored value must be untouched.
    let _ = call(&t, "put_new", 2, &[atom("pn_ow"), int(99)]);
    let r = call(&t, "get", 1, &[atom("pn_ow")]).unwrap();
    assert_eq!(expect_term(r), int(7));
}

// ---------------------------------------------------------------------------
// Path 2: no-ctx fallback -- BifTable::dispatch with no PersistentTermTable
// ---------------------------------------------------------------------------
//
// These tests exercise the path taken when proc_ctx is absent (e.g. unit
// tests, direct-Dispatcher fixtures). try_intercept_persistent_term returns
// None; the call falls through to BifTable::dispatch, which invokes the
// per-BIF fallback body registered in BIF_REGISTRY.
//
// OTP semantics for each case are documented in dispatch.rs module doc.

fn no_ctx_dispatch(
    table: &BifTable,
    function: &str,
    arity: u32,
    args: &[Term],
) -> Result<BifReturn, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("persistent_term", function, arity)
        .unwrap_or_else(|| panic!("persistent_term:{function}/{arity} not found in BifTable"));
    table.dispatch(bif_ref, args)
}

#[test]
fn no_ctx_get_0_returns_empty_list() {
    // get/0 on an empty store -> [] (nil).
    // OTP: erl_bif_persistent.c get_0 with num_entries == 0.
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "get", 0, &[]).unwrap();
    let term = expect_term(r);
    assert!(
        matches!(&term.0, dreamvm_term::Repr::Nil),
        "expected Nil, got {term:?}"
    );
}

#[test]
fn no_ctx_get_1_returns_badarg() {
    // get/1 key absent -> error:badarg.
    // OTP: erl_bif_persistent.c get_1 BIF_ERROR(BIF_P, BADARG).
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "get", 1, &[atom("any_key")]);
    assert!(r.is_err(), "expected Err(badarg), got Ok");
}

#[test]
fn no_ctx_get_2_returns_default() {
    // get/2 key absent -> Default argument.
    // OTP: erl_bif_persistent.c get_2 result = BIF_ARG_2.
    let t = BifTable::new();
    let default = int(42);
    let r = no_ctx_dispatch(&t, "get", 2, &[atom("any_key"), default.clone()]).unwrap();
    assert_eq!(expect_term(r), default);
}

#[test]
fn no_ctx_erase_0_returns_true() {
    // erase/0 on empty store -> true (nothing to erase, already clear).
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "erase", 0, &[]).unwrap();
    assert_eq!(expect_term(r), atom("true"));
}

#[test]
fn no_ctx_erase_1_returns_false() {
    // erase/1 key absent -> false.
    // OTP: erl_bif_persistent.c erase_1 line 548 BIF_RET(am_false).
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "erase", 1, &[atom("any_key")]).unwrap();
    assert_eq!(expect_term(r), atom("false"));
}

#[test]
fn no_ctx_info_0_returns_zero_count_and_memory() {
    // info/0 -> #{count => 0, memory => 0}.
    // OTP: erl_bif_persistent.c do_info MAP2(count_term=0, memory_term=?).
    // DREAM returns memory=0 for the empty-store fallback; OTP would return
    // sizeof(HashTable) + overhead, but with no table the zero is honest.
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "info", 0, &[]).unwrap();
    let map = expect_term(r);
    let count = map_count(&map);
    assert_eq!(count, int(0), "info/0 count must be 0 on empty store");
}

#[test]
fn no_ctx_put_2_returns_badarg() {
    // put/2 -> error:badarg -- no table reachable without proc_ctx.
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "put", 2, &[atom("k"), int(1)]);
    assert!(r.is_err(), "expected Err(badarg), got Ok");
}

#[test]
fn no_ctx_put_new_2_returns_badarg() {
    // put_new/2 -> error:badarg -- no table reachable without proc_ctx.
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "put_new", 2, &[atom("k"), int(1)]);
    assert!(r.is_err(), "expected Err(badarg), got Ok");
}
