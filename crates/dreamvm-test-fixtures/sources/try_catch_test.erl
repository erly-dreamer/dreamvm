-module(try_catch_test).
-export([safe_divide/2, catch_throw/1, try_error/1, crash_capture_stack/0]).

%% safe_divide/2: uses try/catch to return {ok, Q} or {error, badarith}.
%% Exercises the try/try_case/try_end opcode family.
safe_divide(A, B) ->
    try A div B of
        Q -> {ok, Q}
    catch
        error:badarith -> {error, badarith}
    end.

%% catch_throw/1: uses `catch` expression to capture a thrown value.
%% Exercises the catch/catch_end opcode family.
catch_throw(V) ->
    catch throw(V).

%% try_error/1: exercises the error class branch in a try/catch.
try_error(Reason) ->
    try erlang:error(Reason) of
        _ -> ok
    catch
        error:R -> {caught, R}
    end.

%% crash_capture_stack/0: catches an error AND captures the stacktrace via
%% the `Class:Reason:Stack` clause. The compiler emits the
%% `build_stacktrace` opcode here (OTP #153) to materialise the raw
%% stacktrace handle the runtime delivers in X[2] into a proper list of
%% `{Mod, Fun, Arity, Loc}` tuples. Returns `{C, R, S}` so a test can
%% assert that `S` is a non-empty list naming this function's MFA.
crash_capture_stack() ->
    try erlang:error(boom) of
        _ -> ok
    catch
        C:R:S -> {C, R, S}
    end.
