//! `process_info(self(), [dictionary | _])` (the LIST-of-keys form) must
//! return the LIVE process dictionary, exactly as the single-key form does.
//!
//! `proc_lib:my_info_1/3` (the crash-report builder) calls
//! `process_info(self(), [registered_name, dictionary, ...])` and pattern-
//! matches `{dictionary, Dict}` out of the result. The single-key
//! `process_info(self(), dictionary)` is served by the interp's self-intercept
//! against the live `ProcessImpl::pdict`; the list form previously fell through
//! to the layer-6 BIF, whose `dictionary` stub returns `{dictionary, []}` for
//! self (the pdict lives at layer 7, unreachable from there). That empty dict
//! corrupted `proc_lib`'s crash-report pipeline.
//!
//! This test fails against the pre-fix interpreter: `list_dict/0` would see
//! `{dictionary, []}` from the list form, so the `=:=` against the live
//! single-key dict (`[{a,1},{b,2}]`) would be `false`.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `escript`):
//!   list_dict/0        -> true
//!   list_dict_sorted/0 -> [{a, 1}, {b, 2}]

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "process_info_self_list_dict";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("process_info_self_list_dict fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// The list-form dictionary equals the single-key dictionary AND equals the
/// seeded `[{a,1},{b,2}]` -- i.e. the list form sees the live pdict.
#[test]
fn list_form_dictionary_reads_live_pdict() {
    assert_eq!(
        run("list_dict"),
        atom("true"),
        "process_info(self(), [dictionary]) must return the live pdict, \
         identical to the single-key form (not the layer-6 stub's [])"
    );
}

/// The exact sorted contents of the list-form dictionary.
#[test]
fn list_form_dictionary_exact_contents() {
    let pair = |k: &str, v: i64| Term::Tuple(vec![atom(k), integer(v)]);
    let expected = cons(pair("a", 1), cons(pair("b", 2), Term::Nil));
    assert_eq!(run("list_dict_sorted"), expected);
}
