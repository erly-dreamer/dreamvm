%% Fixture for the iter-11 cross-module try-catch reproduction.
%%
%% The CALLEE half: a function that raises each of the three exception
%% classes. Paired with `cross_module_try_caller`, which wraps an
%% `apply/3` of these in a try-catch and asserts the catch fires.
-module(cross_module_try_callee).
-export([raise_error/0, raise_throw/0, raise_exit/0, raise_case_clause/0]).

raise_error() ->
    error(boom).

raise_throw() ->
    throw(boom).

raise_exit() ->
    exit(boom).

%% Mirrors the iter-11 surface: logger's `case ... of ok -> ok end`
%% fails when the inner call returns a shape that has no clause. The
%% case_clause error is what failed to propagate through `apply/3` in
%% the kernel-boot reproduction; this fixture lets us hit the same
%% bytecode shape in isolation.
raise_case_clause() ->
    case make_unmatchable() of
        ok -> ok
    end.

make_unmatchable() ->
    {error, callback_crashed}.
