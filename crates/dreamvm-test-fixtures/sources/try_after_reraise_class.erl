%% Differential probe: the 2-arg `raise` instruction OTP emits at a
%% `try ... after ... end` handler (`{bif,raise,...,[Trace,Value],_}`,
%% opcode `i_raise`) must RE-RAISE THE IN-FLIGHT EXCEPTION'S CLASS, not the
%% atom that happens to sit in X[0]. When the `after` block does real work
%% (a `send`, not a trivial `ok`), the compiler reuses X[0] as a scratch
%% register for the `after` body, clobbering the class atom that `try_case`
%% parked there. OTP's `i_raise` recovers the class from the in-flight
%% exception (`erts_sanitize_freason`, `beam_common.c:1089`), NOT from X[0].
%%
%% A VM that reads the (clobbered) X[0] mis-classifies an `exit` or `throw`
%% re-raise as `error`, which turns the error-class exit-reason shape
%% `{Reason, Stacktrace}` loose -- exactly the corruption that turned
%% `gen_server`'s `{stop, normal, Reply, State}` exit into a spurious
%% `{normal, Stacktrace}` crash + linked-caller kill.
%%
%% OTP 29.0.1 oracle (verified live, `erlc` + `escript`):
%%   exit_normal/0    -> {exit, normal}
%%   exit_reason/0    -> {exit, my_reason}
%%   throw_reason/0   -> {throw, my_thrown}
%%   error_reason/0   -> {error, my_error}
-module(try_after_reraise_class).
-export([
    exit_normal/0,
    exit_reason/0,
    throw_reason/0,
    error_reason/0,
    nested_try/1,
    nested_try_shallow_control/0,
    repeat_nested_try/2
]).

%% Each variant runs `raise_X/0` inside a `try ... after Side end` whose
%% `after` body has a real side effect (a self-send), forcing the compiler
%% to clobber X[0] before the re-raise, then catches the propagated
%% exception and reports its {Class, Reason}.

exit_normal() ->
    catch_class(fun raise_exit_normal/0).

exit_reason() ->
    catch_class(fun raise_exit_reason/0).

throw_reason() ->
    catch_class(fun raise_throw/0).

error_reason() ->
    catch_class(fun raise_error/0).

%% Each recursive call retains its try continuation while the child runs.
%% Normal return then removes one continuation before the parent returns,
%% producing the deep catch-stack return path used by the interpreter fixture.
nested_try(Depth) ->
    nested_try(Depth, 0).

nested_try(0, Count) ->
    Count;
nested_try(Depth, Count) when Depth > 0 ->
    try nested_try(Depth - 1, Count + 1) of
        Result -> Result
    catch
        Class:Reason -> {caught, Class, Reason}
    end.

%% Small same-bytecode control for the nested-try normal-return path.
nested_try_shallow_control() ->
    nested_try(1).

%% Keep a tail-recursive consumer for repeated real-BEAM execution without
%% turning the fixture into a synthetic interpreter-algorithm benchmark. The
%% returned requested count is observable only after every iteration reaches
%% the zero-count clause.
repeat_nested_try(Count, Depth) when Count >= 0 ->
    repeat_nested_try(Count, Count, Depth).

repeat_nested_try(Requested, 0, Depth) ->
    {done, Depth, Requested};
repeat_nested_try(Requested, Remaining, Depth) when Remaining > 0 ->
    Depth = nested_try(Depth),
    repeat_nested_try(Requested, Remaining - 1, Depth).

catch_class(Fun) ->
    try guard(Fun)
    catch Class:Reason -> {Class, Reason}
    end.

%% `try ... after Side end` with a non-trivial `after` body. The called
%% `Fun()` raises; the `after` self-send clobbers X[0]; the re-raise must
%% preserve the original class.
guard(Fun) ->
    try Fun()
    after
        self() ! after_ran
    end.

raise_exit_normal() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(exit, normal, ST).

raise_exit_reason() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(exit, my_reason, ST).

raise_throw() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(throw, my_thrown, ST).

raise_error() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(error, my_error, ST).
