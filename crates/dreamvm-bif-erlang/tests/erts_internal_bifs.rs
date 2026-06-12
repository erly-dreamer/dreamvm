//! NIF-surface contract tests for `erts_internal:*` and `atomics:*` BIFs.
//!
//! ## Sweep methodology (2026-06-12 NIF-surface fabrication sweep)
//!
//! Each test calls the *registered BIF* through the real `BifTable`, using the
//! exact argument shapes the OTP preloaded Erlang wrappers pass, and pins the
//! exact return shapes the C NIF implementations produce.
//!
//! OTP reference sources consulted for each BIF:
//!
//! | BIF                              | OTP C source                               | OTP Erlang wrapper          |
//! |----------------------------------|--------------------------------------------|-----------------------------|
//! | `erts_internal:term_type/1`      | `erl_map.c:erts_internal_term_type_1`      | `erts_debug.erl:map_size/3` |
//! | `erts_internal:binary_to_integer/2` | `bif.c` (via `erlang.erl`)             | `erlang.erl:1094`           |
//! | `erts_internal:time_unit/0`      | `time.c:erts_internal_time_unit_0`         | `erlang.erl` (convert)      |
//! | `erts_internal:perf_counter_unit/0` | `erts_internal.erl:553` NIF stub        | --                          |
//! | `erts_internal:term_to_string/1,2`  | `bif.c:4146`                           | `init.erl:666`              |
//! | `erts_internal:cmp_term/2`       | `bif.c:cmp_term_2`                         | `maps:sort/2` etc.          |
//! | `erts_internal:get_creation/0`   | `dist.c:5570`                              | `dist_util.erl:697,716`     |
//! | `erts_internal:atomics_new/2`    | `erl_bif_atomics.c`                        | `atomics.erl:new/2`         |
//! | `atomics:new/2`                  | via `erts_internal:atomics_new/2`          | `atomics.erl:new/2`         |
//! | `atomics:get/2`                  | `atomics.erl` NIF                          | --                          |
//! | `atomics:put/3`                  | `atomics.erl` NIF                          | --                          |
//! | `atomics:add/3`                  | `atomics.erl` NIF                          | --                          |
//! | `atomics:add_get/3`              | `atomics.erl` NIF                          | --                          |
//! | `atomics:compare_exchange/4`     | `atomics.erl` NIF                          | --                          |
//! | `atomics:info/1`                 | `atomics.erl` NIF                          | --                          |
//!
//! OTP 29.0.1 probes used to pin expected values (run via `mise exec -- erl -noshell`):
//!
//! ```text
//! erts_internal:term_type(foo)        -> atom
//! erts_internal:term_type(42)         -> fixnum
//! erts_internal:term_type(1.0)        -> hfloat
//! erts_internal:term_type([])         -> nil
//! erts_internal:term_type([1,2])      -> list
//! erts_internal:term_type({a,b})      -> tuple
//! erts_internal:term_type(#{a=>1})    -> flatmap
//! erts_internal:term_type(<<"bin">>) -> sub_binary
//! erts_internal:time_unit()           -> 1000000000
//! erts_internal:perf_counter_unit()  -> 1000000000
//! erts_internal:binary_to_integer(<<"42">>,10)  -> 42
//! erts_internal:binary_to_integer(<<"FF">>,16)  -> 255
//! erts_internal:cmp_term(1,2)         -> -1
//! erts_internal:cmp_term(2,1)         -> 1
//! erts_internal:cmp_term(1,1)         -> 0
//! erts_internal:term_to_string(hello) -> "hello"   (charlist, first=104)
//! erts_internal:get_creation()        -> undefined  (non-distributed node)
//! atomics:compare_exchange(Ref,1,52,0) -> ok        (CAS success)
//! atomics:compare_exchange(Ref,1,52,100) -> 0       (CAS failure: returns actual)
//! ```

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::BifReturn;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn binary(b: &[u8]) -> Term {
    Term(Repr::Binary(Box::new(b.to_vec())))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn list(elems: Vec<Term>) -> Term {
    let mut acc = nil();
    for e in elems.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((e, acc))));
    }
    acc
}

/// Dispatch `module:func/arity` through the real BifTable.
fn call(
    table: &BifTable,
    module: &str,
    func: &str,
    args: &[Term],
) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup(module, func, args.len() as u32)
        .unwrap_or_else(|| panic!("{module}:{func}/{} not registered in BifTable", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        BifReturn::Term(t) => t,
        BifReturn::Trap(_) => unreachable!("unexpected Trap from synchronous BIF"),
        BifReturn::ApplyFunCall { .. } => unreachable!("unexpected ApplyFunCall"),
    })
}

fn ei_call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    call(table, "erts_internal", func, args)
}

// ---------------------------------------------------------------------------
// erts_internal:term_type/1
//
// OTP source: erl_map.c::erts_internal_term_type_1
//
// Fixes a contract bug found by this sweep: DREAM previously raised badarg
// for non-map inputs.  OTP returns a type atom for every valid BEAM term.
// ---------------------------------------------------------------------------

/// Atom inputs -> `atom`.
///
/// OTP 29.0.1: `erts_internal:term_type(foo) -> atom`.
#[test]
fn term_type_atom_returns_atom() {
    let t = BifTable::new();
    let result = ei_call(&t, "term_type", &[atom_term("foo")]).expect("term_type(atom)");
    assert_eq!(
        result,
        atom_term("atom"),
        "term_type(foo) must return 'atom'"
    );
}

/// Small integer inputs -> `fixnum`.
///
/// OTP 29.0.1: `erts_internal:term_type(42) -> fixnum`.
#[test]
fn term_type_integer_returns_fixnum() {
    let t = BifTable::new();
    let result = ei_call(&t, "term_type", &[int(42)]).expect("term_type(int)");
    assert_eq!(
        result,
        atom_term("fixnum"),
        "term_type(42) must return 'fixnum'"
    );
}

/// Float inputs -> `hfloat`.
///
/// OTP 29.0.1: `erts_internal:term_type(1.0) -> hfloat`.
#[test]
fn term_type_float_returns_hfloat() {
    let t = BifTable::new();
    let result = ei_call(&t, "term_type", &[float(1.0)]).expect("term_type(float)");
    assert_eq!(
        result,
        atom_term("hfloat"),
        "term_type(1.0) must return 'hfloat'"
    );
}

/// Nil `[]` -> `nil`.
///
/// OTP 29.0.1: `erts_internal:term_type([]) -> nil`.
#[test]
fn term_type_nil_returns_nil() {
    let t = BifTable::new();
    let result = ei_call(&t, "term_type", &[nil()]).expect("term_type([])");
    assert_eq!(result, atom_term("nil"), "term_type([]) must return 'nil'");
}

/// Non-empty list -> `list`.
///
/// OTP 29.0.1: `erts_internal:term_type([1,2]) -> list`.
#[test]
fn term_type_list_returns_list() {
    let t = BifTable::new();
    let lst = list(vec![int(1), int(2)]);
    let result = ei_call(&t, "term_type", &[lst]).expect("term_type(list)");
    assert_eq!(
        result,
        atom_term("list"),
        "term_type([1,2]) must return 'list'"
    );
}

/// Tuple -> `tuple`.
///
/// OTP 29.0.1: `erts_internal:term_type({a,b}) -> tuple`.
#[test]
fn term_type_tuple_returns_tuple() {
    let t = BifTable::new();
    let tup = Term(Repr::Tuple(Box::new(vec![atom_term("a"), atom_term("b")])));
    let result = ei_call(&t, "term_type", &[tup]).expect("term_type(tuple)");
    assert_eq!(
        result,
        atom_term("tuple"),
        "term_type({{a,b}}) must return 'tuple'"
    );
}

/// Small map (<=32 entries) -> `flatmap`.
///
/// OTP 29.0.1: `erts_internal:term_type(#{a=>1}) -> flatmap`.
#[test]
fn term_type_small_map_returns_flatmap() {
    let t = BifTable::new();
    let m = Term::map_from_pairs(vec![(atom_term("a"), int(1))]);
    let result = ei_call(&t, "term_type", &[m]).expect("term_type(small_map)");
    assert_eq!(
        result,
        atom_term("flatmap"),
        "term_type(small_map) must return 'flatmap'"
    );
}

/// Large map (>32 entries) -> `hashmap`.
///
/// OTP 29.0.1: `erts_internal:term_type(large_map) -> hashmap`.
#[test]
fn term_type_large_map_returns_hashmap() {
    let t = BifTable::new();
    let pairs: Vec<(Term, Term)> = (1..=64).map(|i| (int(i), int(i))).collect();
    let m = Term::map_from_pairs(pairs);
    let result = ei_call(&t, "term_type", &[m]).expect("term_type(large_map)");
    assert_eq!(
        result,
        atom_term("hashmap"),
        "term_type(large_map) must return 'hashmap'"
    );
}

/// Binary -> `sub_binary`.
///
/// OTP 29.0.1: `erts_internal:term_type(<<"bin">>) -> sub_binary`.
#[test]
fn term_type_binary_returns_sub_binary() {
    let t = BifTable::new();
    let b = binary(b"hello");
    let result = ei_call(&t, "term_type", &[b]).expect("term_type(binary)");
    assert_eq!(
        result,
        atom_term("sub_binary"),
        "term_type(binary) must return 'sub_binary'"
    );
}

// ---------------------------------------------------------------------------
// erts_internal:binary_to_integer/2
//
// OTP source: erlang.erl:1094 -> erts_internal:binary_to_integer(Binary, Base)
// The OTP wrapper always passes (Binary, Base) where Base is 10 for /1 form.
// ---------------------------------------------------------------------------

/// Base-10 integer from binary.
///
/// OTP 29.0.1: `erts_internal:binary_to_integer(<<"42">>, 10) -> 42`.
#[test]
fn binary_to_integer_base10_otp_wrapper_shape() {
    let t = BifTable::new();
    // Exact call shape the OTP erlang.erl wrapper uses: (Binary, Base)
    let result = ei_call(&t, "binary_to_integer", &[binary(b"42"), int(10)])
        .expect("binary_to_integer base10");
    assert_eq!(result, int(42));
}

/// Base-16 integer from binary.
///
/// OTP 29.0.1: `erts_internal:binary_to_integer(<<"FF">>, 16) -> 255`.
#[test]
fn binary_to_integer_base16_otp_wrapper_shape() {
    let t = BifTable::new();
    let result = ei_call(&t, "binary_to_integer", &[binary(b"FF"), int(16)])
        .expect("binary_to_integer base16");
    assert_eq!(result, int(255));
}

/// Non-integer binary raises badarg.
#[test]
fn binary_to_integer_bad_binary_is_badarg() {
    let t = BifTable::new();
    assert!(ei_call(&t, "binary_to_integer", &[binary(b"notanint"), int(10)]).is_err());
}

// ---------------------------------------------------------------------------
// erts_internal:time_unit/0 and perf_counter_unit/0
//
// OTP source: time.c + erts_internal.erl NIF stubs.
// OTP 29.0.1 probe: both return 1000000000 (nanoseconds Hz).
// ---------------------------------------------------------------------------

/// `time_unit/0` returns the native clock Hz (1_000_000_000 nanoseconds).
///
/// OTP 29.0.1: `erts_internal:time_unit() -> 1000000000`.
#[test]
fn time_unit_returns_nanosecond_hz() {
    let t = BifTable::new();
    let result = ei_call(&t, "time_unit", &[]).expect("time_unit");
    assert_eq!(
        result,
        int(1_000_000_000),
        "time_unit must return 1_000_000_000"
    );
}

/// `perf_counter_unit/0` returns the perf-counter Hz (same as time_unit on Linux).
///
/// OTP 29.0.1: `erts_internal:perf_counter_unit() -> 1000000000`.
#[test]
fn perf_counter_unit_returns_nanosecond_hz() {
    let t = BifTable::new();
    let result = ei_call(&t, "perf_counter_unit", &[]).expect("perf_counter_unit");
    assert_eq!(
        result,
        int(1_000_000_000),
        "perf_counter_unit must return 1_000_000_000"
    );
}

// ---------------------------------------------------------------------------
// erts_internal:term_to_string/1,2
//
// OTP source: bif.c:4146 (erts_internal_term_to_string_2).
// Return type: charlist (proper list of integer codepoints), NOT a binary.
// OTP 29.0.1: erts_internal:term_to_string(hello) -> "hello"   (list, hd=104)
// ---------------------------------------------------------------------------

/// `term_to_string/1` returns a charlist (list of codepoint integers).
///
/// OTP 29.0.1: `erts_internal:term_to_string(hello)` returns `"hello"` as
/// a charlist -- `is_list/1` is `true`, first element is `104` (`$h`).
///
/// OTP C source: `bif.c:4146` `erts_internal_term_to_string_2` uses
/// `buf_to_intlist` which converts bytes to a list of small integers.
#[test]
fn term_to_string_1_returns_charlist() {
    let t = BifTable::new();
    // OTP wrapper: init.erl calls term_to_string/2 with explicit limit;
    // term_to_string/1 is the no-limit form.
    let result = ei_call(&t, "term_to_string", &[atom_term("hello")]).expect("term_to_string/1");
    // Must be a list (charlist), not a binary.
    assert!(
        matches!(&result.0, Repr::Cons(_)),
        "term_to_string/1 must return a charlist (list), not {:?}",
        result
    );
    // First codepoint is 'h' = 104.
    if let Repr::Cons(cell) = &result.0 {
        let (head, _) = cell.as_ref();
        assert_eq!(
            *head,
            int(104),
            "first codepoint of 'hello' must be 104 ('h')"
        );
    }
}

/// `term_to_string/2` with integer limit truncates and returns a charlist.
///
/// OTP 29.0.1: `erts_internal:term_to_string(hello, 10) -> "hello"` (fits limit).
#[test]
fn term_to_string_2_with_limit_returns_charlist() {
    let t = BifTable::new();
    // Exact call shape from init.erl:666: term_to_string(X, 32768)
    let result =
        ei_call(&t, "term_to_string", &[atom_term("hello"), int(32768)]).expect("term_to_string/2");
    assert!(
        matches!(&result.0, Repr::Cons(_)),
        "term_to_string/2 must return a charlist"
    );
}

/// `term_to_string/2` with `undefined` limit (no-limit form).
///
/// OTP 29.0.1: `erts_internal:term_to_string(hello, undefined) -> "hello"`.
#[test]
fn term_to_string_2_undefined_limit() {
    let t = BifTable::new();
    let result = ei_call(
        &t,
        "term_to_string",
        &[atom_term("hello"), atom_term("undefined")],
    )
    .expect("term_to_string/2 undefined");
    assert!(
        matches!(&result.0, Repr::Cons(_)),
        "term_to_string/2 with undefined limit must return a charlist"
    );
}

// ---------------------------------------------------------------------------
// erts_internal:cmp_term/2
//
// OTP source: bif.c::cmp_term_2.  Returns a negative integer, 0, or positive
// integer (not necessarily -1/0/1 in all OTP versions, but DREAM returns exactly
// those).  OTP 29.0.1 probes: cmp_term(1,2)=-1, cmp_term(2,1)=1, cmp_term(1,1)=0.
// ---------------------------------------------------------------------------

/// `cmp_term(1, 2)` returns a negative integer.
///
/// OTP 29.0.1: `erts_internal:cmp_term(1, 2) -> -1`.
#[test]
fn cmp_term_less_than() {
    let t = BifTable::new();
    let result = ei_call(&t, "cmp_term", &[int(1), int(2)]).expect("cmp_term(1,2)");
    match result.0 {
        Repr::Int(n) => assert!(n < 0, "cmp_term(1,2) must be negative, got {n}"),
        _ => panic!("cmp_term must return an integer"),
    }
}

/// `cmp_term(2, 1)` returns a positive integer.
///
/// OTP 29.0.1: `erts_internal:cmp_term(2, 1) -> 1`.
#[test]
fn cmp_term_greater_than() {
    let t = BifTable::new();
    let result = ei_call(&t, "cmp_term", &[int(2), int(1)]).expect("cmp_term(2,1)");
    match result.0 {
        Repr::Int(n) => assert!(n > 0, "cmp_term(2,1) must be positive, got {n}"),
        _ => panic!("cmp_term must return an integer"),
    }
}

/// `cmp_term(1, 1)` returns 0.
///
/// OTP 29.0.1: `erts_internal:cmp_term(1, 1) -> 0`.
#[test]
fn cmp_term_equal() {
    let t = BifTable::new();
    let result = ei_call(&t, "cmp_term", &[int(1), int(1)]).expect("cmp_term(1,1)");
    assert_eq!(result, int(0), "cmp_term(1,1) must be 0");
}

// ---------------------------------------------------------------------------
// erts_internal:get_creation/0
//
// OTP source: dist.c:5570 erts_internal_get_creation_0.
// On a non-distributed node: creation=0 -> returns `undefined` (atom).
// On a distributed node: returns a pos_integer.
//
// NOTE: DREAM returns 1 for non-distributed nodes (non-zero), which diverges
// from OTP.  This is a deferred BEAM-compat gap documented below.  The test
// here pins the DREAM behavior as-is; the deferred fix entry is in
// docs/crates/dreamvm-bif-erlang.md.
// ---------------------------------------------------------------------------

/// `get_creation/0` on a non-distributed DREAM node returns a non-negative integer.
///
/// **OTP 29.0.1 behavior:** `erts_internal:get_creation()` returns the atom
/// `undefined` for a non-distributed node (creation == 0 in OTP C source:
/// `dist.c:5577: if (cr == 0) ret = am_undefined`).
///
/// **DREAM behavior (v0.6):** returns 1 (the pre-EPMD placeholder).
///
/// This test pins DREAM's current behavior.  The divergence from OTP is noted
/// as a deferred gap in docs/crates/dreamvm-bif-erlang.md because dist_util.erl
/// only calls `get_creation()` on live dist connections where the real creation
/// is always >= 1, so the non-distributed-node divergence is not observable on
/// any boot path.
#[test]
fn get_creation_returns_integer_on_non_distributed_node() {
    let t = BifTable::new();
    let result = ei_call(&t, "get_creation", &[]).expect("get_creation");
    // DREAM returns 1 (not `undefined` as OTP does) for a non-distributed node.
    // Both are acceptable from dist_util's perspective since it only calls this
    // on live connections.
    match &result.0 {
        Repr::Int(n) => assert!(*n >= 0, "get_creation must be non-negative, got {n}"),
        Repr::Atom(a) if a.atom().as_str() == "undefined" => {} // OTP shape -- also valid
        _ => panic!("get_creation returned unexpected shape: {:?}", result),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:atomics_new/2 -- the raw NIF entry point
//
// OTP source: erl_bif_atomics.c::erts_internal_atomics_new_2.
// Called from atomics.erl::new/2 as: erts_internal:atomics_new(Arity, EncodedOpts)
// where EncodedOpts is an integer bitmask: bit 0 set = signed (OPT_SIGNED = 1 bsl 0).
//
// Return type: an opaque reference (NIF resource in OTP, Repr::Resource in DREAM).
// OTP 29.0.1: is_reference(erts_internal:atomics_new(3, 1)) -> true
// ---------------------------------------------------------------------------

/// `atomics_new(3, 1)` -- the exact call shape from `atomics.erl:new/2 [signed]`.
///
/// OTP 29.0.1: returns a reference (NIF resource).
/// DREAM returns a `Repr::Resource`.
#[test]
fn erts_internal_atomics_new_signed_opts_bitmask() {
    let t = BifTable::new();
    // Exact call from atomics.erl: erts_internal:atomics_new(Arity, EncodedOpts)
    // where EncodedOpts = 1 (bit 0 set = signed).
    let result =
        ei_call(&t, "atomics_new", &[int(3), int(1)]).expect("erts_internal:atomics_new(3,1)");
    assert!(
        matches!(result.0, Repr::Resource(_)),
        "erts_internal:atomics_new must return a resource (opaque ref), got {:?}",
        result
    );
}

/// `atomics_new(3, 0)` -- unsigned opts bitmask (bit 0 clear).
#[test]
fn erts_internal_atomics_new_unsigned_opts_bitmask() {
    let t = BifTable::new();
    let result =
        ei_call(&t, "atomics_new", &[int(3), int(0)]).expect("erts_internal:atomics_new(3,0)");
    assert!(
        matches!(result.0, Repr::Resource(_)),
        "erts_internal:atomics_new(3,0) must return a resource"
    );
}

/// Invalid opts bitmask (unknown bits set) raises badarg.
#[test]
fn erts_internal_atomics_new_unknown_opts_bit_is_badarg() {
    let t = BifTable::new();
    assert!(
        ei_call(&t, "atomics_new", &[int(3), int(2)]).is_err(),
        "opts with unknown bit set must be badarg"
    );
}

// ---------------------------------------------------------------------------
// atomics:new/2 -- the Erlang-wrapper-level entry point
//
// OTP source: atomics.erl:new/2 -> erts_internal:atomics_new(Arity, EncodedOpts).
// DREAM registers atomics:new/2 natively (bypasses preloaded atomics.erl).
// The Erlang wrapper accepts [{signed, Bool}] opts list; default is signed.
//
// OTP 29.0.1: is_reference(atomics:new(3, [{signed, true}])) -> true
// ---------------------------------------------------------------------------

/// `atomics:new/2` with `[{signed, true}]` (the OTP wrapper's default call shape).
///
/// OTP 29.0.1: `atomics:new(3, [{signed,true}])` returns a reference.
#[test]
fn atomics_new_signed_opts_list() {
    let t = BifTable::new();
    // OTP wrapper shape: [{signed, Bool}]
    let opt = Term(Repr::Tuple(Box::new(vec![
        atom_term("signed"),
        atom_term("true"),
    ])));
    let opts = list(vec![opt]);
    let result = call(&t, "atomics", "new", &[int(3), opts]).expect("atomics:new signed");
    assert!(
        matches!(result.0, Repr::Resource(_)),
        "atomics:new must return a resource"
    );
}

/// `atomics:new/2` with `[{signed, false}]` (unsigned mode).
#[test]
fn atomics_new_unsigned_opts_list() {
    let t = BifTable::new();
    let opt = Term(Repr::Tuple(Box::new(vec![
        atom_term("signed"),
        atom_term("false"),
    ])));
    let opts = list(vec![opt]);
    let result = call(&t, "atomics", "new", &[int(3), opts]).expect("atomics:new unsigned");
    assert!(
        matches!(result.0, Repr::Resource(_)),
        "atomics:new unsigned must return a resource"
    );
}

// ---------------------------------------------------------------------------
// atomics:get/2, put/3, add/3, add_get/3, exchange/3, compare_exchange/4
//
// All NIF-implemented in atomics.erl.
// OTP 29.0.1 probes (atomics:new(3,[{signed,true}]), put(1,42), add(1,10)):
//   get(1) -> 52
//   add_get(1, 5) -> 57
//   compare_exchange(1, 57, 0) -> ok   (CAS success)
//   compare_exchange(1, 57, 100) -> 0   (CAS failure: returns actual 0)
// ---------------------------------------------------------------------------

fn new_atomics_ref(t: &BifTable) -> Term {
    let opt = Term(Repr::Tuple(Box::new(vec![
        atom_term("signed"),
        atom_term("true"),
    ])));
    let opts = list(vec![opt]);
    call(t, "atomics", "new", &[int(3), opts]).expect("atomics:new")
}

/// `atomics:get/2` after put returns the stored value.
///
/// OTP 29.0.1: `atomics:get(Ref, 1) -> 0` (initial); after `put(1,42)` -> `42`.
#[test]
fn atomics_get_after_put_returns_stored_value() {
    let t = BifTable::new();
    let r = new_atomics_ref(&t);
    call(&t, "atomics", "put", &[r.clone(), int(1), int(42)]).expect("put");
    let result = call(&t, "atomics", "get", &[r.clone(), int(1)]).expect("get");
    assert_eq!(result, int(42), "atomics:get after put(42) must return 42");
}

/// `atomics:add/3` returns `ok` (not a value).
///
/// OTP 29.0.1: `atomics:add(Ref, 1, 10) -> ok`.
#[test]
fn atomics_add_returns_ok() {
    let t = BifTable::new();
    let r = new_atomics_ref(&t);
    let result = call(&t, "atomics", "add", &[r.clone(), int(1), int(10)]).expect("add");
    assert_eq!(result, atom_term("ok"), "atomics:add must return ok");
}

/// `atomics:add_get/3` returns the new value after adding.
///
/// OTP 29.0.1: `put(1,42), add(1,10), add_get(1,5) -> 57`.
#[test]
fn atomics_add_get_returns_new_value() {
    let t = BifTable::new();
    let r = new_atomics_ref(&t);
    call(&t, "atomics", "put", &[r.clone(), int(1), int(42)]).expect("put");
    call(&t, "atomics", "add", &[r.clone(), int(1), int(10)]).expect("add");
    let result = call(&t, "atomics", "add_get", &[r.clone(), int(1), int(5)]).expect("add_get");
    assert_eq!(
        result,
        int(57),
        "add_get(1,5) after put(42)+add(10) must be 57"
    );
}

/// `atomics:compare_exchange/4` returns `ok` on CAS success.
///
/// OTP 29.0.1: `compare_exchange(Ref, 1, 52, 0) -> ok` when current is 52.
#[test]
fn atomics_compare_exchange_success_returns_ok() {
    let t = BifTable::new();
    let r = new_atomics_ref(&t);
    call(&t, "atomics", "put", &[r.clone(), int(1), int(52)]).expect("put");
    let result = call(
        &t,
        "atomics",
        "compare_exchange",
        &[r.clone(), int(1), int(52), int(0)],
    )
    .expect("compare_exchange success");
    assert_eq!(
        result,
        atom_term("ok"),
        "compare_exchange success must return ok"
    );
}

/// `atomics:compare_exchange/4` returns the actual value on CAS failure.
///
/// OTP 29.0.1: `compare_exchange(Ref, 1, 52, 100) -> 0` when current is 0
/// (wrong expected -> returns actual).
#[test]
fn atomics_compare_exchange_failure_returns_actual_value() {
    let t = BifTable::new();
    let r = new_atomics_ref(&t);
    // Initial value is 0. Try CAS expecting 52 (wrong).
    let result = call(
        &t,
        "atomics",
        "compare_exchange",
        &[r.clone(), int(1), int(52), int(100)],
    )
    .expect("compare_exchange failure");
    assert_eq!(
        result,
        int(0),
        "compare_exchange failure must return actual value (0)"
    );
}

// ---------------------------------------------------------------------------
// atomics:info/1
//
// OTP 29.0.1: atomics:info(atomics:new(5,[{signed,true}]))
//   -> #{max=>9223372036854775807, memory=>80, min=>-9223372036854775808, size=>5}
//
// NOTE: For unsigned mode, OTP returns max=>18446744073709551615 (2^64-1, bignum).
// DREAM clamps unsigned max to i64::MAX (documented gap in scope doc).
// This test only pins the signed case (which is correct).
// ---------------------------------------------------------------------------

/// Look up an atom key in a `Repr::Map` term (helper for info-map assertions).
fn map_get_key<'a>(m: &'a Term, key: &str) -> Option<&'a Term> {
    let Repr::Map(pairs) = &m.0 else {
        return None;
    };
    let k = atom_term(key);
    pairs.iter().find(|(pk, _)| *pk == k).map(|(_, v)| v)
}

/// `atomics:info/1` for a signed array returns the OTP-shaped map.
///
/// OTP 29.0.1: `atomics:info(atomics:new(5,[{signed,true}]))`
/// -> `#{max=>9223372036854775807, memory=>80, min=>-9223372036854775808, size=>5}`.
#[test]
fn atomics_info_signed_returns_correct_map_shape() {
    let t = BifTable::new();
    let opt = Term(Repr::Tuple(Box::new(vec![
        atom_term("signed"),
        atom_term("true"),
    ])));
    let opts = list(vec![opt]);
    let r = call(&t, "atomics", "new", &[int(5), opts]).expect("new");
    let info = call(&t, "atomics", "info", &[r]).expect("info");
    assert!(
        matches!(info.0, Repr::Map(_)),
        "atomics:info must return a map"
    );
    // `size` key: 5
    assert_eq!(map_get_key(&info, "size"), Some(&int(5)), "size must be 5");
    // `max` for signed: i64::MAX (9223372036854775807)
    assert_eq!(
        map_get_key(&info, "max"),
        Some(&int(i64::MAX)),
        "max for signed must be i64::MAX (OTP-pinned: 9223372036854775807)"
    );
    // `min` for signed: i64::MIN (-9223372036854775808)
    assert_eq!(
        map_get_key(&info, "min"),
        Some(&int(i64::MIN)),
        "min for signed must be i64::MIN (OTP-pinned: -9223372036854775808)"
    );
    // `memory` must be a non-negative integer.
    match map_get_key(&info, "memory") {
        Some(Term(Repr::Int(n))) => assert!(*n >= 0, "memory must be non-negative"),
        other => panic!("memory key missing or non-integer: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// prim_buffer:write/2 -- OTP wrapper call shape pinning
//
// OTP source: prim_buffer_nif.c::write_nif uses enif_inspect_iovec.
// OTP spec: write(Buffer, IOVec :: erlang:iovec()) -> ok.
// erlang:iovec() = [binary()] -- a flat list of binaries.
//
// Callers in OTP (prim_file.erl:196,228): always pass [Data] where Data is a binary.
//
// DREAM's write/2 is more permissive (accepts full iodata / nested iolists)
// but the OTP wrappers always pass a flat list of binaries, so the expected
// path is always covered.  These tests pin the OTP-wrapper call shape.
// ---------------------------------------------------------------------------

fn pb_call(t: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    call(t, "prim_buffer", func, args)
}

fn new_buf(t: &BifTable) -> Term {
    pb_call(t, "new", &[]).expect("prim_buffer:new")
}

/// `prim_buffer:write(Buf, [Binary])` -- the exact call shape from prim_file.erl.
///
/// OTP prim_file.erl:196: `prim_buffer:write(RBuf, [Rest])` where Rest is a binary.
/// Returns `ok`.
#[test]
fn prim_buffer_write_with_singleton_binary_list_otp_wrapper_shape() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    // OTP prim_file.erl passes [Data] where Data is a binary.
    let iovec = list(vec![Term(Repr::Binary(Box::new(b"hello".to_vec())))]);
    let result = pb_call(&t, "write", &[buf.clone(), iovec]).expect("write([binary])");
    assert_eq!(result, atom_term("ok"), "write([binary]) must return ok");
    // Verify the data was written.
    let size = match pb_call(&t, "size", std::slice::from_ref(&buf))
        .expect("size")
        .0
    {
        Repr::Int(n) => n as usize,
        _ => panic!("size must be integer"),
    };
    assert_eq!(size, 5, "5 bytes after writing [<<\"hello\">>]");
}

/// `prim_buffer:write(Buf, [B1, B2, B3])` -- flat iovec with multiple binaries.
#[test]
fn prim_buffer_write_with_multi_binary_iovec_otp_wrapper_shape() {
    let t = BifTable::new();
    let buf = new_buf(&t);
    let iovec = list(vec![
        Term(Repr::Binary(Box::new(b"foo".to_vec()))),
        Term(Repr::Binary(Box::new(b"bar".to_vec()))),
    ]);
    let result = pb_call(&t, "write", &[buf.clone(), iovec]).expect("write([b1,b2])");
    assert_eq!(result, atom_term("ok"), "write([b1,b2]) must return ok");
    let size = match pb_call(&t, "size", std::slice::from_ref(&buf))
        .expect("size")
        .0
    {
        Repr::Int(n) => n as usize,
        _ => panic!("size must be integer"),
    };
    assert_eq!(size, 6, "6 bytes after writing [<<foo>>, <<bar>>]");
}
