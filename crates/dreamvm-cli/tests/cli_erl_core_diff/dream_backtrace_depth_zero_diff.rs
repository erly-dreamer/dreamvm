//! Differential test: `erlang:system_flag(backtrace_depth, 0)` must still
//! leave the raise-site frame in an auto-generated exception stacktrace.
//!
//! OTP's `save_stacktrace` (`erts/emulator/beam/beam_common.c`) computes
//! `max_depth = MAX(erts_backtrace_depth - 1, 0)` for the frames ABOVE the
//! raise site, but the raise-site frame itself is never counted against that
//! cap -- so `backtrace_depth` 0 still yields a ONE-frame stacktrace, not an
//! empty one. `erlang:raise/3`'s cap on a caller-*supplied* trace
//! (`bif.c:1617-1627`) has the same floor.
//!
//! DREAM's `cap_provided_stacktrace` (the `raise/3` recap path) already had
//! this floor; `build_stacktrace_term` (the path for every auto-generated
//! exception -- `erlang:error/1,2,3`, `badarg`, `badmatch`, ...) did not,
//! producing an EMPTY stacktrace at `backtrace_depth` 0 where OTP keeps one
//! frame (observability/introspection parity regression).

#[allow(unused_imports)]
use crate::support;

use support::{
    normalize_escript_module_names, otp_root, run_dream_escript, run_otp_escript, tempdir,
};

const PROBE_SRC: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   OriginalHeap = erlang:system_flag(min_heap_size, 234),\n\
    \x20   {min_heap_size, RoundedHeap} = erlang:system_info(min_heap_size),\n\
    \x20   PreviousHeap = erlang:system_flag(min_heap_size, 377),\n\
    \x20   {min_heap_size, UpperHeap} = erlang:system_info(min_heap_size),\n\
    \x20   _ = erlang:system_flag(min_heap_size, OriginalHeap),\n\
    \x20   io:format(\"MIN_HEAP=~p~n\", [{RoundedHeap,PreviousHeap,UpperHeap}]),\n\
    \x20   _ = erlang:system_flag(backtrace_depth, 0),\n\
    \x20   R = (try level(20) catch C:E:S -> {C,E,length(S)} end),\n\
    \x20   io:format(\"R=~p~n\", [R]),\n\
    \x20   halt(0).\n\
    \n\
    level(0) -> erlang:error(boom);\n\
    level(N) -> X = level(N-1), X + 1.\n";

#[test]
fn dream_backtrace_depth_zero_keeps_one_frame_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("backtrace-depth-test");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE_SRC).expect("write probe escript");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);

    // Bindings-aware compare: escript's compiled module name embeds a
    // non-deterministic pid/random suffix that differs run to run, so
    // normalize it before diffing the actual content.
    let otp_norm = normalize_escript_module_names(&otp);
    let dream_norm = normalize_escript_module_names(&dream);

    assert!(
        otp_norm.contains("MIN_HEAP={376,376,610}"),
        "OTP min_heap_size must round 234 to 376, return 376, and round 377 to 610\n{otp}"
    );

    // Oracle sanity: a 20-level-deep non-tail recursive raise, with
    // backtrace_depth forced to 0, still reports a ONE-frame stacktrace
    // (the raise site), never zero.
    assert!(
        otp_norm.contains("R={error,boom,1}"),
        "OTP oracle drifted: backtrace_depth 0 must still keep one frame\n\
         OTP output:\n{otp}"
    );

    assert_eq!(
        dream_norm, otp_norm,
        "DREAM's auto-generated stacktrace at backtrace_depth 0 does not match \
         OTP's one-frame floor (expected {{error,boom,1}}).\n\
         DREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
}

#[test]
fn module_name_normalizer_handles_non_ascii_text_before_the_token() {
    assert_eq!(
        support::normalize_escript_module_names("\u{2192}foo__escript__1__2__3__4 x"),
        "\u{2192}SCRIPT_MODULE x"
    );
}
