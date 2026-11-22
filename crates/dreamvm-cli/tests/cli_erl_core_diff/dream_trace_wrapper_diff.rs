//! Differential: `erlang:trace/3` and `erlang:trace_pattern/2,3` run
//! erlang.erl's own wrappers, DREAM vs pinned OTP 29. A `{tracer, Module,
//! State}` or `{meta, Module, State}` module that is not loaded is loaded
//! by calling its `enabled/3` first (`ensure_tracer_module_loaded`), so a
//! missing one raises `undef` from that call. The internal BIFs' errors keep
//! OTP's `erl_erts_errors` cause (`badopt` for the flag list, checked before
//! `How`; `match_spec`; `none` for the `MFA`), which the wrappers re-raise
//! for the caller with its own arguments.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

/// A tracer module whose callbacks are plain Erlang, not the NIFs a tracer
/// module needs, so loading it succeeds and the trace call is a `badopt`.
const LAZY_TRACER_SRC: &str = r#"-module(lazy_tracer).
-export([enabled/3, trace/5]).
enabled(_, _, _) -> discard.
trace(_, _, _, _, _) -> ok.
"#;

const PROBE_SRC: &str = r#"-module(dream_trace_wrapper_probe).
-export([main/0, f/0]).
f() -> ok.
line(L, V) -> io:format("~s -> ~0p~n", [L, V]).
probe(F) ->
    try F() of V -> {ok, V}
    catch C:R:S ->
        [{M, Fn, A, Info} | _] = S,
        Ar = if is_list(A) -> length(A); true -> A end,
        Fmt = try erl_erts_errors:format_error(R, S) catch _:_ -> no_format end,
        {C, R, {M, Fn, Ar}, proplists:get_value(error_info, Info), Fmt}
    end.
main() ->
    line("lazy_loaded_before", code:is_loaded(lazy_tracer)),
    line("trace_lazy", probe(fun() -> erlang:trace(self(), true, [call, {tracer, lazy_tracer, []}]) end)),
    line("lazy_loaded_after", code:is_loaded(lazy_tracer) =/= false),
    erlang:trace(self(), false, [all]),
    line("trace_missing", probe(fun() -> erlang:trace(self(), true, [call, {tracer, no_such_tracer_mod, []}]) end)),
    line("trace_bad_flag", probe(fun() -> erlang:trace(self(), true, [bad_flag]) end)),
    line("trace_bad_pid", probe(fun() -> erlang:trace(bad, true, [call]) end)),
    line("trace_bad_how", probe(fun() -> erlang:trace(self(), sometimes, [call]) end)),
    line("tp2_bad", probe(fun() -> erlang:trace_pattern(bad, true) end)),
    line("tp3_bad_flags", probe(fun() -> erlang:trace_pattern({?MODULE, f, 0}, true, [bad]) end)),
    line("tp3_bad_ms", probe(fun() -> erlang:trace_pattern({?MODULE, f, 0}, [bad_ms], [local]) end)),
    line("tp2_ok", probe(fun() -> erlang:trace_pattern({?MODULE, f, 0}, true) end)),
    line("tp_send", probe(fun() -> erlang:trace_pattern(send, true, []) end)),
    line("tp_send2", probe(fun() -> erlang:trace_pattern('receive', true) end)),
    line("tp_meta_missing", probe(fun() -> erlang:trace_pattern({?MODULE, f, 0}, true, [{meta, no_such_meta_mod, []}]) end)),
    line("tp_off", erlang:trace_pattern({?MODULE, '_', '_'}, false, [local, meta, call_count])),
    halt(0).
"#;

#[test]
fn trace_wrappers_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-wrapper");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[
            ("lazy_tracer", LAZY_TRACER_SRC),
            ("dream_trace_wrapper_probe", PROBE_SRC),
        ],
    );
    support::assert_erl_eval_matches_otp(
        "trace wrappers",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_wrapper_probe:main().",
        &[],
        15,
    );
}
