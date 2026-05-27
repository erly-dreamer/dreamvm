%% Exercises: make_fun3, call_fun, call_fun2, apply, apply_last.
%%
%% Each exported function is one exercise:
%%   make_fun/0           -- make_fun3: build a 0-capture fun, invoke it.
%%   make_fun_env/1       -- make_fun3: capture a variable in env, invoke it.
%%   call_local_fun/1     -- call_fun: store a fun in a variable, call it.
%%   compose/2            -- call_fun2: higher-order; apply a fun to a value.
%%   apply_local/2        -- apply opcode: erlang:apply/3 lowered to apply.
%%   badfun_raises/0      -- error:badfun raised when non-fun is called.
-module(fun_call_test).
-export([make_fun/0, make_fun_env/1, call_local_fun/1,
         compose/2, apply_local/2, badfun_raises/0]).

%% make_fun/0
%% Creates a fun with no captured variables and calls it.
%% The compiler emits make_fun3 + call_fun.
make_fun() ->
    F = fun() -> 42 end,
    F().

%% make_fun_env/1
%% Creates a fun that captures X in its environment, then calls it.
%% The compiler emits make_fun3 (with env) + call_fun.
make_fun_env(X) ->
    F = fun() -> X + 1 end,
    F().

%% call_local_fun/1
%% Applies a locally-defined fun to an argument.
%% call_fun with arity 1.
call_local_fun(N) ->
    F = fun(X) -> X * X end,
    F(N).

%% compose/2
%% Applies fun F to value V. Exercises call_fun2 path.
%% The compiler's optimiser often emits call_fun2 for known-fun variables.
compose(F, V) ->
    F(V).

%% apply_local/2
%% Uses erlang:apply/3 to call a function in this module by name.
%% The compiler emits the apply opcode for apply/2 with a local fun.
apply_local(Fun, Args) ->
    erlang:apply(Fun, Args).

%% badfun_raises/0
%% Calling a non-fun should raise error:{badfun, NotAFun}.
%% Returns the caught exception class and reason.
badfun_raises() ->
    try
        NotAFun = 42,
        NotAFun()
    catch
        error:{badfun, _} -> badfun_caught
    end.
