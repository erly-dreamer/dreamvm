//! GAP-14 regression: `ets:foldl/3` reached via a TAIL call (`call_ext_only`),
//! threading a `dict` accumulator through `dict:store/3` -- the
//! `dialyzer_codeserver:ets_dict_to_dict/1` shape that gates the dialyzer PLT
//! build (DT-4) and analysis read path (DT-3).
//!
//! ## The bug
//!
//! The `call_ext_only` ETS HO-BIF dispatch arm hand-rolled the closure-entry
//! frame handling instead of using the shared `ho_tail_apply_fun_call` helper
//! (which the lists/maps tail arms use). It popped the
//! `APPLY_FUN_RETURN_SENTINEL` that `setup_closure_entry` had just pushed and
//! mistook it for the caller frame, setting `resume_ip = closure_entry_ip`. On
//! fold completion the sentinel handler jumped back to the closure ENTRY instead
//! of the caller, re-running the closure head against the accumulator -- the
//! head match (`fun({K,V}, Acc)`) then failed on the acc list, surfacing as
//! `function_clause` / `{badrecord, ...}` inside `dict`'s internals. The arm
//! also never re-pushed the sentinel.
//!
//! This is why `dreamvm dialyzer --build_plt` crashed at
//! `dialyzer_codeserver.erl:122` with `{badrecord, ok}` just after "Removing
//! edges... done": the codeserver's `ets_dict_to_dict/1` is a TAIL-called
//! `ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table)`.
//!
//! The fix routes the `call_ext_only` ETS arm through `ho_tail_apply_fun_call`,
//! identical to the lists/maps tail arms: it pops the sentinel, inspects the
//! real caller frame below it to compute `resume_ip`, and re-pushes the
//! sentinel.
//!
//! ## What pins what
//!
//! - `via_wrapper/1` is the FAILING shape: `ets:foldl` lives in its own
//!   function (`ets_dict_to_dict/1`), tail-called from `via_wrapper/1` -- the
//!   exact codeserver call chain. Fails pre-fix; passes after.
//! - `inline/1` runs the IDENTICAL fold inline (not via a tail-called wrapper).
//!   It never hit the buggy tail arm; it always passed and guards the fix from
//!   over-reach.
//!
//! Run through the real multi-process scheduler (`run_scheduled`) so the
//! slot-boundary GC fires between callback invocations -- the parked-
//! continuation resume path the bug lived on.
//!
//! OTP 29.0.5 oracle (verified live):
//!   via_wrapper(5) -> [{1,10},{2,20},{3,30},{4,40},{5,50}]
//!   inline(5)      -> [{1,10},{2,20},{3,30},{4,40},{5,50}]

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

const FIXTURE: &str = "ets_foldl_tail_call_resume_test";

fn run(function: &str, n: i64) -> erly_etf::Term {
    let mut harness = Harness::new();
    harness
        .load_fixture("otp/dict")
        .expect("otp/dict fixture must load");
    harness
        .load_fixture(FIXTURE)
        .expect("ets_foldl_tail_call_resume_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[integer(n)])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}({n}) raised: {e}"))
}

/// The bug: a TAIL-called `ets:foldl` threading a `dict` accumulator (the
/// dialyzer codeserver conversion) must equal OTP byte-for-byte. Fails pre-fix
/// with `function_clause` / `{badrecord, ...}` because the resume jumps back to
/// the closure entry instead of the caller.
#[test]
fn ets_foldl_tail_called_dict_store_resumes_to_caller() {
    let expected = parse_term_notation("[{1,10},{2,20},{3,30},{4,40},{5,50}]").unwrap();
    assert_eq!(
        run("via_wrapper", 5),
        expected,
        "tail-called ets:foldl + dict:store (the dialyzer codeserver conversion) \
         must equal OTP 29.0.5; pre-fix the resume jumps back to the closure entry"
    );
}

/// Control: the IDENTICAL fold run INLINE (not via a tail-called wrapper). This
/// path used the non-tail dispatch arm, which was always correct; it guards the
/// fix from over-reaching into the inline arm.
#[test]
fn ets_foldl_inline_dict_store_control() {
    let expected = parse_term_notation("[{1,10},{2,20},{3,30},{4,40},{5,50}]").unwrap();
    assert_eq!(run("inline", 5), expected);
}
