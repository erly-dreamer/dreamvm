%% Exercises the exception-raising BIFs and the distinct exception classes.
%%
%% OTP source: erts/emulator/beam/bif.c:1426-1444 (error_1, error_2),
%% erts/emulator/beam/error.h:122 (the EXC_* class encoding). erlang:error/2
%% constructs the same `error` class as error/1 but records the second
%% argument (the function's argument list) in the stacktrace -- the *reason*
%% term is still just the first argument, not a tuple of reason+args.
-module(exceptions).
-export([
    raise_error/1,
    raise_throw/1,
    raise_exit/1,
    divide/2,
    raise_error_with_args/0
]).
raise_error(Reason) -> erlang:error(Reason).
raise_throw(Value) -> throw(Value).
raise_exit(Reason) -> erlang:exit(Reason).
divide(_A, 0) -> erlang:error(badarith);
divide(A, B) -> A div B.

%% erlang:error/2: the raised exception's class is `error` and its reason is
%% the first argument (`my_reason`); the [1, 2] argument list is attached to
%% the synthetic stacktrace frame, not folded into the reason. Nullary so the
%% interp oracle (integer-only arg parser) can drive it and pin the reason.
raise_error_with_args() -> erlang:error(my_reason, [1, 2]).
