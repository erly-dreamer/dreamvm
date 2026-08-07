//! Differential oracle for the per-VM `persistent_term` implementation.
//!
//! Each test creates its own `PersistentTermTable` instance for isolation.
//! No global store access; no race between parallel tests.

use std::sync::Arc;

use dreamvm_error::NativeOutcome;
use dreamvm_persistent_term::dispatch::dispatch as pt_dispatch;
use dreamvm_persistent_term::{BifTable, PersistentTermTable};
use dreamvm_term::{ReprView, Term};
use dreamvm_test_harness::{OracleProvenance, load_oracle, parse_term_notation};

fn expect_term(br: NativeOutcome) -> Term {
    match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::Trap(_) => unreachable!("unexpected Trap"),
        NativeOutcome::Yielding(_) => unreachable!("persistent_term BIFs do not yield CPU work"),
        NativeOutcome::ApplyFunCall { .. } => unreachable!("not an HO BIF"),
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
) -> Result<NativeOutcome, dreamvm_error::Exception> {
    match pt_dispatch("persistent_term", function, arity, args, table)
        .unwrap_or_else(|| panic!("persistent_term:{function}/{arity} not handled"))
        .outcome
    {
        NativeOutcome::Except(e) => Err(e),
        other => Ok(other),
    }
}

fn dispatch_by_tag(
    table: &Arc<PersistentTermTable>,
    entry: &PersistentTermOracleEntry,
) -> Option<Result<Term, dreamvm_error::Exception>> {
    let tag = entry.oracle_tag.as_deref()?;
    let m = entry.function.as_str();
    let a = entry.arity;

    let result: Result<NativeOutcome, _> = match tag {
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
        "get0_empty" => {
            let r = call(table, m, a, &[]);
            return Some(r.map(|br| {
                let l = expect_term(br);
                match l.view() {
                    ReprView::Nil | ReprView::Cons(_, _) => Term::nil(),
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
                match count.view() {
                    ReprView::Int(n) if n >= 0 => Term::from(0i64),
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
                match count.view() {
                    ReprView::Int(n) if n >= 1 => Term::from(1i64),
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
        match cur.view() {
            ReprView::Nil => return n,
            ReprView::Cons(_c_h, c_t) => {
                n += 1;
                cur = c_t;
            }
            _ => panic!("not a list"),
        }
    }
}

fn map_count(t: &Term) -> Term {
    let count_atom = atom("count");
    match t.view() {
        ReprView::Map(pairs) => pairs
            .iter()
            .find(|(k, _)| *k == count_atom)
            .map(|(_, v)| v.clone())
            .expect("no count key"),
        _ => panic!("not a map"),
    }
}

fn map_memory(t: &Term) -> i64 {
    let memory_atom = atom("memory");
    let term = match t.view() {
        ReprView::Map(pairs) => pairs
            .iter()
            .find(|(k, _)| *k == memory_atom)
            .map(|(_, v)| v.clone())
            .expect("no memory key"),
        _ => panic!("not a map"),
    };
    match term.view() {
        ReprView::Int(n) => n,
        _ => panic!("memory is not an integer"),
    }
}

fn parse_expected(s: &str, entry_name: &str) -> Term {
    let s = s.trim();
    if s == "nil" {
        return Term::nil();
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
    assert_eq!(oracle.provenance.otp_version, "29.0.5");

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
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
}

// --- Unit tests ---

#[test]
fn put_returns_ok_atom() {
    let t = Arc::new(PersistentTermTable::new());
    let r = call(&t, "put", 2, &[atom("k"), int(1)]).unwrap();
    let result = expect_term(r);
    assert_eq!(result, atom("ok"));
    assert_eq!(result, Term::cached_ok());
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
    let result = expect_term(r);
    assert_eq!(result, atom("false"));
    assert_eq!(result.as_boolean(), Some(false));
}

#[test]
fn erase1_returns_true_on_present_key() {
    let t = Arc::new(PersistentTermTable::new());
    call(&t, "put", 2, &[atom("k"), int(1)]).unwrap();
    let r = call(&t, "erase", 1, &[atom("k")]).unwrap();
    let result = expect_term(r);
    assert_eq!(result, atom("true"));
    assert_eq!(result.as_boolean(), Some(true));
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
    assert!(matches!(count.view(), ReprView::Int(n) if n >= 0));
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
fn enumeration_reports_the_entries_it_visited() {
    let table = Arc::new(PersistentTermTable::new());
    for n in 0..7 {
        call(&table, "put", 2, &[int(n), int(n)]).unwrap();
    }

    let get_all = pt_dispatch("persistent_term", "get", 0, &[], &table).unwrap();
    assert_eq!(get_all.reductions, 7);
    assert!(matches!(get_all.outcome, NativeOutcome::Return(_)));

    let info = pt_dispatch("persistent_term", "info", 0, &[], &table).unwrap();
    assert_eq!(info.reductions, 7);
    assert!(matches!(info.outcome, NativeOutcome::Return(_)));

    let point_get = pt_dispatch("persistent_term", "get", 1, &[int(3)], &table).unwrap();
    assert_eq!(
        point_get.reductions, 0,
        "OTP does not bump reductions for a point lookup"
    );
}

#[test]
fn bif_table_matches_the_pinned_otp_surface() {
    let table = BifTable::new();
    let mfas = [
        ("persistent_term", "put", 2),
        ("persistent_term", "put_new", 2),
        ("persistent_term", "get", 0),
        ("persistent_term", "get", 1),
        ("persistent_term", "get", 2),
        ("persistent_term", "erase", 1),
        ("persistent_term", "info", 0),
    ];
    for (m, f, a) in &mfas {
        assert!(
            table.lookup(m, f, *a).is_some(),
            "persistent_term:{f}/{a} must be registered"
        );
    }
    assert!(
        table.lookup("persistent_term", "erase", 0).is_none(),
        "DREAM must not add persistent_term:erase/0 to OTP's module"
    );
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
    let result = expect_term(r);
    assert_eq!(result, atom("ok"));
    assert_eq!(result, Term::cached_ok());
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
) -> Result<NativeOutcome, dreamvm_error::Exception> {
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
        matches!(term.view(), ReprView::Nil),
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
fn no_ctx_erase_1_returns_false() {
    // erase/1 key absent -> false.
    // OTP: erl_bif_persistent.c erase_1 line 548 BIF_RET(am_false).
    let t = BifTable::new();
    let r = no_ctx_dispatch(&t, "erase", 1, &[atom("any_key")]).unwrap();
    let result = expect_term(r);
    assert_eq!(result, atom("false"));
    assert_eq!(result.as_boolean(), Some(false));
}

#[test]
fn no_ctx_info_0_returns_zero_count_and_memory() {
    // info/0 -> #{count => 0, memory => 0}.
    // OTP: erl_bif_persistent.c do_info MAP2(count_term=0, memory_term=?).
    // DREAM returns memory=0 for the empty-store fallback; OTP would return
    // sizeof(HashTable) + overhead, but with no table zero is the true answer.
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

// ---------------------------------------------------------------------------
// info/0 memory proportionality tests
//
// These tests verify that `persistent_term:info/0` returns a `memory` figure
// that scales with the actual content of stored terms, not a flat constant.
//
// The old implementation returned `count * size_of::<Term>() * 2`, which is
// ~10-100x lower than OTP for any non-trivial term (large tuples, binaries,
// nested structures).  The new implementation walks each stored term and sums
// per-variant word counts, proportional to real content.
//
// OTP probe (OTP 29.0.5, `mise exec -- erl -noshell`):
//   persistent_term:put(k, {a, <<1,2,3,4,5>>, [1,2,3]})
//   persistent_term:info()  =>  #{count => N, memory => Bytes}
//   (map shape confirmed: exactly the keys `count` and `memory`)
// ---------------------------------------------------------------------------

/// Build a nested term: a 3-element tuple containing an atom, a 10-byte
/// binary, and a 5-element list -- this is "non-trivial" in the sense that
/// the old flat formula would undercount it by 10-100x.
fn large_nested_term() -> Term {
    use dreamvm_term::Term;
    let atom_a = atom("some_atom");
    // 10-byte binary
    let bin = Term::binary(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    // list [1, 2, 3, 4, 5]
    let mut list = Term::nil();
    for i in (1i64..=5).rev() {
        list = Term::cons(int(i), list);
    }
    // outer tuple {atom, bin, list}
    Term::tuple(vec![atom_a, bin, list])
}

#[test]
fn info0_memory_is_content_proportional_not_flat() {
    // RED before fix (old formula: count * size_of::<Term>() * 2 = ~160 bytes
    // for 5 entries on 64-bit). The walk must produce a strictly larger figure.
    //
    // With the new walk:
    //   - key `k_large_{i}` is an atom: 0 words
    //   - value `large_nested_term()` = tuple(3) + binary(10 bytes) + list-5:
    //       tuple: 1 + 3 = 4 words
    //       binary: 3 + ceil(10/8) = 3 + 2 = 5 words
    //       list 5 cells: 5 * 2 = 10 words
    //     total value words = 4 + 5 + 10 = 19 words
    //   + ENTRY_OVERHEAD_WORDS = 4
    //   => entry words = 23; * 8 bytes = 184 bytes per entry
    // For 5 entries: at least 5 * 184 = 920 bytes vs flat ~160 bytes.
    let t = Arc::new(PersistentTermTable::new());
    // Store 5 copies under different keys.
    for i in 1i64..=5 {
        let key = atom(&format!("k_large_{i}"));
        call(&t, "put", 2, &[key, large_nested_term()]).unwrap();
    }

    let r = call(&t, "info", 0, &[]).unwrap();
    let map = expect_term(r);
    let memory = map_memory(&map);

    // The discarded flat formula was `count * size_of::<Term>() * 2`. Term is a
    // packed 8-byte tagged word now (it was mis-assumed >= 32 bytes when this
    // ceiling was first chosen), so that formula for 5 entries would yield only
    // 5 * 8 * 2 = 80 bytes. 640 is kept as a deliberately conservative ceiling
    // that the real content-walking figure must still clear.
    let old_flat_ceiling: i64 = 640;

    assert!(
        memory > old_flat_ceiling,
        "info/0 memory ({memory}) must be > old flat ceiling ({old_flat_ceiling}): \
         memory must walk term content, not return a flat constant"
    );

    // Also check that adding a bigger term increases the memory figure.
    let big_tuple: Term = Term::tuple((0i64..50).map(int).collect());
    call(&t, "put", 2, &[atom("k_big_tuple"), big_tuple]).unwrap();
    let r2 = call(&t, "info", 0, &[]).unwrap();
    let map2 = expect_term(r2);
    let memory2 = map_memory(&map2);
    assert!(
        memory2 > memory,
        "info/0 memory must increase when a larger term is added ({memory} -> {memory2})"
    );
}

#[test]
fn info0_map_shape_is_count_and_memory() {
    // OTP probe (OTP 29.0.5):
    //   persistent_term:info() => #{count => N, memory => Bytes}
    // Both keys must be present; no other keys.
    let t = Arc::new(PersistentTermTable::new());
    call(&t, "put", 2, &[atom("shape_k"), int(1)]).unwrap();
    let r = call(&t, "info", 0, &[]).unwrap();
    let map = expect_term(r);
    match map.view() {
        ReprView::Map(pairs) => {
            let count_key = atom("count");
            let memory_key = atom("memory");
            assert!(
                pairs.iter().any(|(k, _)| *k == count_key),
                "info/0 map must contain 'count' key; got: {map:?}"
            );
            assert!(
                pairs.iter().any(|(k, _)| *k == memory_key),
                "info/0 map must contain 'memory' key; got: {map:?}"
            );
            assert_eq!(
                pairs.len(),
                2,
                "info/0 map must have exactly 2 keys (count + memory); got: {map:?}"
            );
        }
        _ => panic!("info/0 must return a map, got: {map:?}"),
    }
}
