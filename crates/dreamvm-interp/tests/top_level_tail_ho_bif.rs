//! Step-3 regression: a higher-order BIF (`ets:foldl/3`) tail-called as a
//! process's ENTIRE body -- an empty/sentinel caller stack, no real frame to
//! resume into.
//!
//! ## The gap
//!
//! When a HO BIF traps for closure dispatch, `setup_closure_entry` pushes an
//! `APPLY_FUN_RETURN_SENTINEL` frame and the tail arms route through
//! `ho_tail_apply_fun_call`, which pops that sentinel and inspects the frame
//! BELOW it:
//!
//! - a real caller frame (`len=2`): resume at its `return_ip` -- the ETS
//!   GAP-14 path the `ets_foldl_tail_call_resume` test already covers;
//! - a sentinel / empty stack (`len=1`): the HO BIF was tail-called as a whole
//!   process body, so resume via `TAIL_TRACE_RETURN_SENTINEL` (a top-level tail
//!   return that honours the halt sentinel).
//!
//! The BIF (`bif_apply_fun_call_step`) and NIF-intercept (`op_nif_start_bif_-
//! intercept`) `ApplyFunCall` tail arms previously hand-rolled the frame
//! handling and faulted `InterpError::UnsupportedInstruction` on exactly the
//! `caller_is_sentinel` / empty-stack case instead of running the fold. Step 3
//! routes both through the shared `ho_tail_apply_fun_call` helper, so a HO BIF
//! tail-called as an entire process body now RUNS to completion and returns to
//! process exit. No prior test exercised the `caller_is_sentinel` branch.
//!
//! ## What pins what
//!
//! - `whole_body/1` is the FAILING-class shape: `ets:foldl/3` is the literal
//!   tail body of the entry function, so the fold's sentinel sits directly on
//!   the process-entry sentinel -> the `caller_is_sentinel` top-level-tail
//!   resume. This is the bare `spawn(fun() -> ho_bif(...) end)`-shaped edge the
//!   Step-3 fix targets.
//! - `via_caller/1` runs the IDENTICAL fold from a NON-tail caller (a real
//!   return frame below the sentinel, the `len=2` branch): it always worked and
//!   guards the fix from over-reach.
//!
//! The fixture is committed pre-compiled against the `mise.toml`-pinned OTP
//! (29.0.5) and lives inside the interp test crate -- it is NOT a shared
//! `dreamvm-test-fixtures` entry, carries no `.provenance.toml` row, and is
//! untouched by `cargo xtask gen-fixtures`.
//!
//! OTP 29.0.5 oracle (verified live):
//!   whole_body(5) -> 150   (10 + 20 + 30 + 40 + 50)
//!   via_caller(5) -> 150

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm::Vm;
use erly_etf::Term;

const FIXTURE_BYTES: &[u8] = include_bytes!("fixtures/top_level_tail_ho_bif.beam");

fn run(function: &str, n: i64) -> Term {
    let mut vm = Vm::new();
    vm.load_bytes(FIXTURE_BYTES)
        .expect("top_level_tail_ho_bif.beam must load");
    vm.run_scheduled_etf("top_level_tail_ho_bif", function, &[integer(n)])
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}({n}) raised: {e:?}"))
}

/// The Step-3 case: `ets:foldl/3` as a process's whole tail body runs to
/// completion and yields the fold result (the `caller_is_sentinel` /
/// `TAIL_TRACE_RETURN_SENTINEL` resume), instead of faulting
/// `UnsupportedInstruction`.
#[test]
fn ho_bif_as_whole_process_body_resumes_to_exit() {
    assert_eq!(
        run("whole_body", 5),
        integer(150i64),
        "ets:foldl/3 tail-called as the entire process body must run to \
         completion and return its accumulator (OTP 29.0.5 oracle = 150)"
    );
}

/// Control: the identical fold reached with a real caller frame below the
/// sentinel (`len=2`). Guards the top-level-tail fix from over-reach -- this
/// path always worked.
#[test]
fn ho_bif_with_real_caller_frame_unaffected() {
    assert_eq!(
        run("via_caller", 5),
        integer(150i64),
        "the same fold from a non-tail caller frame must still equal the \
         OTP 29.0.5 oracle (150)"
    );
}
