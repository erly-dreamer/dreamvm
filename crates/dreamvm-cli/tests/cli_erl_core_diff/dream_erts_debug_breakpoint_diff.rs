//! Differential: `erts_debug:breakpoint/2` and the `int` interpreter it drives,
//! DREAM vs pinned OTP.
//!
//! `erts_debug:breakpoint(MFA, true)` marks every loaded function matching the
//! pattern except BIFs; a call entering a marked function then goes to the
//! process's `error_handler:breakpoint(M, F, Args)` instead, which returns to
//! the call's caller. The committed probe compares:
//!
//! - the `badarg` verdicts and the matched counts (BIFs of `math` are not
//!   counted);
//! - the reroute for a local call, a local tail call, an external call,
//!   `apply/3`, and a fun call, with the probe module as the error handler;
//! - a `call_count` breakpoint on a marked function still counting the call;
//! - `int:i/1` interpreting the target through `error_handler:breakpoint/3` and
//!   the meta-interpreter, then `int:n/1` restoring compiled calls.
//!
//! A marked function whose process has no loaded handler exporting
//! `breakpoint/3` crashes the pinned OTP's JIT emulator
//! (OTP 29 x86 JIT segfault in `emit_debug_bp`). DREAM raises `undef` for the marked
//! function there, as OTP's own emulator loop does (`i_debug_breakpoint` in
//! `erts/emulator/beam/emu/trace_instrs.tab`); the last test pins that.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

const TARGET_SOURCE: &str =
    include_str!("../../../dreamvm-test-support/sources/erts_debug_breakpoint_target.erl");

/// A code directory with both fixtures and the target's source, which
/// `int:i/1` looks for beside the `.beam`.
fn code_dir() -> support::TempDir {
    let dir = tempdir("erts-debug-breakpoint");
    for module in ["erts_debug_breakpoint_test", "erts_debug_breakpoint_target"] {
        std::fs::write(
            dir.join(format!("{module}.beam")),
            dreamvm_test_support::fixtures::fixture_bytes(module),
        )
        .expect("stage fixture");
    }
    std::fs::write(dir.join("erts_debug_breakpoint_target.erl"), TARGET_SOURCE)
        .expect("stage target source");
    dir
}

#[test]
fn breakpoint_verdicts_counts_and_reroutes_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    support::assert_erl_eval_matches_otp(
        "erts_debug:breakpoint/2",
        &otp_root,
        &code_dir(),
        &[],
        "[io:format(\"~s -> ~0p~n\", [K, V]) || {K, V} <- erts_debug_breakpoint_test:probe()], \
         halt(0).",
        &[],
        8,
    );
}

#[test]
fn int_interprets_a_module_through_the_breakpoint_reroute_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    support::assert_erl_eval_matches_otp(
        "int:i/1",
        &otp_root,
        &code_dir(),
        &[],
        "io:format(\"interpret -> ~0p~n\", [erts_debug_breakpoint_test:interpret()]), halt(0).",
        &[],
        1,
    );
}

#[test]
fn a_marked_function_without_a_breakpoint_handler_raises_undef() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let run = support::run_erl_eval(
        true,
        &otp_root,
        &code_dir(),
        &[],
        "T = erts_debug_breakpoint_target, \
         {module, T} = code:ensure_loaded(T), \
         1 = erts_debug:breakpoint({T, inner, 1}, true), \
         process_flag(error_handler, no_such_error_handler), \
         R = try T:outer(5) catch C:E:St -> \
                 {C, E, [{M, F, A} || {M, F, A, _} <- lists:sublist(St, 2)]} end, \
         io:format(\"missing -> ~0p~n\", [R]), halt(0).",
        &[],
    );
    assert_eq!(
        support::verdicts(&run.combined(), " -> "),
        "missing -> {error,undef,[{erts_debug_breakpoint_target,inner,[5]},\
         {erts_debug_breakpoint_target,outer,1}]}",
        "{}",
        run.combined()
    );
}
