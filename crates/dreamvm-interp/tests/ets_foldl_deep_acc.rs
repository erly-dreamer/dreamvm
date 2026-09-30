//! GAP-11 regression: `ets:foldl/3` threading a heap-record accumulator
//! through a DEEP pure-Erlang callback call.
//!
//! Mirrors `dialyzer_codeserver:ets_dict_to_dict/1`
//! (`ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table)`),
//! the conversion that gates both the dialyzer PLT build (DT-4) and the
//! analysis read path (DT-3): the fold callback runs a non-trivial
//! pure-Erlang call that allocates enough to force a slot-boundary GC, while
//! threading a record (tagged-tuple) accumulator.
//!
//! Pre-fix the native `ets:foldl/3` HO-BIF callback boundary corrupted the
//! accumulator across the callback's GC -- the parked continuation's `acc`
//! was rooted, but the accumulator the next callback received in `args[1]`
//! pointed at a from-space cell the collection reclaimed, surfacing as
//! `{badrecord, ...}` / the atom `ok`. Run through the real multi-process
//! scheduler (`run_scheduled`) so the slot-boundary GC fires between each
//! callback invocation.
//!
//! OTP 29.0.5 oracle (verified live):
//!   ets_deep()    -> [{5,50},{4,40},{3,30},{2,20},{1,10}]
//!   lists_deep()  -> [{5,50},{4,40},{3,30},{2,20},{1,10}]
//!   direct_deep() -> [{2,20},{1,10}]
//!
//! `lists_deep` / `direct_deep` are controls running the IDENTICAL callback
//! body via `lists:foldl` and a direct call -- they always passed and guard
//! the fix against over-reach.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::{Harness, parse_term_notation};

const FIXTURE: &str = "ets_foldl_deep_acc_test";

fn run(function: &str) -> erly_etf::Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("ets_foldl_deep_acc_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function} raised: {e}"))
}

fn run_with_dict(function: &str) -> erly_etf::Term {
    let mut harness = Harness::new();
    harness
        .load_fixture("otp/dict")
        .expect("otp/dict fixture must load");
    harness
        .load_fixture(FIXTURE)
        .expect("ets_foldl_deep_acc_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function} raised: {e}"))
}

/// The bug: `ets:foldl` deep-callback record-accumulator threading must equal
/// OTP byte-for-byte. Fails pre-fix with `{badrecord, ...}` / `ok`.
#[test]
fn ets_foldl_deep_callback_threads_record_accumulator() {
    let expected = parse_term_notation("[{5,50},{4,40},{3,30},{2,20},{1,10}]").unwrap();
    assert_eq!(
        run("ets_deep"),
        expected,
        "ets:foldl deep-callback accumulator must thread exactly as OTP 29.0.5"
    );
}

/// Control: identical callback via `lists:foldl` (pure-Erlang HO). Always
/// passed; guards the fix from over-reaching into the shared apply path.
#[test]
fn lists_foldl_deep_callback_control() {
    let expected = parse_term_notation("[{5,50},{4,40},{3,30},{2,20},{1,10}]").unwrap();
    assert_eq!(run("lists_deep"), expected);
}

/// Control: identical callback via a direct call. Always passed.
#[test]
fn direct_deep_callback_control() {
    let expected = parse_term_notation("[{2,20},{1,10}]").unwrap();
    assert_eq!(run("direct_deep"), expected);
}

/// The exact dialyzer-codeserver shape: `ets:foldl(fun({K,V},D)->dict:store(
/// K,V,D) end, dict:new(), Table)`. This is `dialyzer_codeserver:
/// ets_dict_to_dict/1`, which gates both the PLT build and the analysis read
/// path. Fails pre-fix with `{badrecord, ...}` at dict:get_slot/fold_dict.
#[test]
fn ets_foldl_dict_store_callback_matches_otp() {
    let expected = parse_term_notation("[{1,10},{2,20},{3,30},{4,40},{5,50}]").unwrap();
    assert_eq!(
        run_with_dict("ets_dict"),
        expected,
        "ets:foldl+dict:store (the dialyzer codeserver conversion) must equal OTP 29.0.5"
    );
}

/// Control: identical `dict:store` callback via `lists:foldl`. Always passed.
#[test]
fn lists_foldl_dict_store_callback_control() {
    let expected = parse_term_notation("[{1,10},{2,20},{3,30},{4,40},{5,50}]").unwrap();
    assert_eq!(run_with_dict("lists_dict"), expected);
}
