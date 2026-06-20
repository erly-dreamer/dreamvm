%% `erlang:trace/3` flag-list validation + `erlang:trace_info/2` MFA read-back
%% differential (trace match-spec sweep).
%%
%% Two BEAM-observable surfaces this fixture exercises through the real BIFs:
%%
%%   1. `erlang:trace/3` flag-list VALIDATION. OTP raises `badarg` on an unknown
%%      flag atom, on the loose aliases `gc` / `scheduler` (the atoms are
%%      `garbage_collection` / `running`), on a non-`{tracer,_}` 2-tuple, and on
%%      a non-atom flag entry. DREAM previously silently ignored all of these.
%%      The fixture wraps each bad call in try/catch and records whether a
%%      `badarg` fired.
%%
%%   2. `erlang:trace_info({M,F,A}, Item)` read-back for `traced` / `match_spec`
%%      / `all`. OTP returns `{traced, global|local|false}`, `{match_spec,
%%      [] | MatchSpecList | false}`, and an ordered `{all, [...]}` list (or the
%%      bare atom `false` when wholly untraced). DREAM previously hardcoded
%%      `false` for `traced` / `match_spec` and `undefined` for `all`.
%%
%% The fixture traces its OWN `target/1` function (so no stdlib module need be
%% loaded), reads the info back, and returns a structured result the Rust oracle
%% (`dreamvm-sched/tests/trace_info_readback_oracle.rs`) asserts against the
%% OTP-29.0.1-captured expectations.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_bif_trace.c::erts_trace_flags  (flag validation)
%%   - erts/emulator/beam/erl_bif_trace.c::trace_info_func   (read-back shapes)
-module(trace_info_readback).
-export([run/0, target/1]).

%% A trivial traced target. Never actually called -- we only install/read back
%% the pattern on it.
target(X) -> X + 1.

%% Try `erlang:trace/3` with a bad flag list; return `caught_badarg` if it
%% raised `badarg`, else `{no_error, Result}` (the divergence symptom).
expect_badarg(Flags) ->
    W = spawn(fun() -> receive stop -> ok end end),
    R = try erlang:trace(W, true, Flags) of
            V -> {no_error, V}
        catch
            error:badarg -> caught_badarg;
            C:E -> {other_error, C, E}
        end,
    W ! stop,
    R.

run() ->
    %% --- 1. flag-list validation (badarg paths) ---
    Bad = [
        expect_badarg([bogus_flag]),
        expect_badarg([gc]),
        expect_badarg([scheduler]),
        expect_badarg([call, bogus_flag]),
        expect_badarg([{frob, 1}]),
        expect_badarg([42])
    ],

    %% --- 2. trace_info read-back ---
    MFA = {?MODULE, target, 1},

    %% global (default scope)
    erlang:trace_pattern(MFA, true, []),
    Global = {erlang:trace_info(MFA, traced), erlang:trace_info(MFA, match_spec)},
    erlang:trace_pattern(MFA, false, []),

    %% local scope
    erlang:trace_pattern(MFA, true, [local]),
    Local = {erlang:trace_info(MFA, traced), erlang:trace_info(MFA, match_spec)},
    erlang:trace_pattern(MFA, false, [local]),

    %% a real match spec (local)
    MatchSpec = [{'_', [], [{message, hello}]}],
    erlang:trace_pattern(MFA, MatchSpec, [local]),
    Ms = {erlang:trace_info(MFA, traced),
          erlang:trace_info(MFA, match_spec),
          erlang:trace_info(MFA, all)},
    erlang:trace_pattern(MFA, false, [local]),

    %% wholly untraced MFA
    Untraced = {erlang:trace_info(MFA, traced),
                erlang:trace_info(MFA, match_spec),
                erlang:trace_info(MFA, all)},

    {Bad, Global, Local, Ms, Untraced}.
