%% Exercises DREAM's stacktrace fidelity wiring:
%%
%%   1. `{file, "stacktrace_fidelity.erl"}` + `{line, N}` location slots on
%%      caught-exception stack frames (compiled WITH line info, the default
%%      for erlc). OTP carries `[{M, F, A, [{file, File}, {line, Line}]}]`;
%%      DREAM threads the `.beam` `Line` chunk through IR lowering into each
%%      frame's location at raise time.
%%      OTP source: erts/emulator/beam/utils.c:3429 (erts_build_mfa_item).
%%
%%   2. `erlang:raise/3` re-raises with the caller-supplied stacktrace
%%      VERBATIM. OTP `raise_3` stores the supplied trace as `c_p->ftrace`
%%      unchanged (bif.c:1634); a later `try ... catch C:R:S` returns exactly
%%      the term the caller passed. Wrappers that catch + re-raise with a
%%      doctored trace depend on this.
-module(stacktrace_fidelity).
-export([
    catch_local_error/0,
    catch_function_clause/0,
    raise_with_custom_trace/0,
    raise_passthrough/0
]).

%% Raise a local error and catch it, returning the caught stacktrace.
%% The boom/0 helper is a separate function so the top frame's
%% {file, line} is unambiguous (boom's defining line).
catch_local_error() ->
    try boom() catch
        C:R:S -> {C, R, S}
    end.

boom() ->
    error(deliberate).

%% Raise function_clause and catch it, returning the caught stacktrace.
%% The `func_info` fall-through (no clause head matches `nope`) must
%% produce a SINGLE top frame `{stacktrace_fidelity, fc_target, [nope],
%% [{file, "stacktrace_fidelity.erl"}, {line, N}]}` -- args AND location
%% in one frame, matching OTP. The earlier DREAM bug split this into two
%% frames ({...,[nope],[]} then {...,1,[{file,line}]}).
%% OTP source: erts/emulator/beam/beam_emu.c OpCase(func_info).
catch_function_clause() ->
    try fc_target(nope) catch
        C:R:S -> {C, R, S}
    end.

fc_target(matches) -> ok.

%% Catch an exception, then re-raise it with a hand-built (doctored)
%% stacktrace. erlang:raise/3 must round-trip the SUPPLIED trace, not
%% a freshly-built one. The custom trace names a frame that is NOT on
%% the live call stack, so a rebuilt trace would differ observably.
raise_with_custom_trace() ->
    CustomTrace = [{my_mod, my_fun, 2, [{file, "my_mod.erl"}, {line, 42}]}],
    try
        erlang:raise(error, my_reason, CustomTrace)
    catch
        C:R:S -> {C, R, S}
    end.

%% The verbatim term we expect raise_with_custom_trace/0 to round-trip,
%% so the test can compare against a value the .beam itself produced
%% (no hand-construction in Rust of the expected trace).
raise_passthrough() ->
    [{my_mod, my_fun, 2, [{file, "my_mod.erl"}, {line, 42}]}].
