%% Exercises: make_fun3, call_fun, call_fun2, apply, apply_last.
%%
%% Each exported function is one exercise:
%%   make_fun/0           -- make_fun3: build a 0-capture fun, invoke it.
%%   make_fun_env/1       -- make_fun3: capture a variable in env, invoke it.
%%   call_local_fun/1     -- call_fun: store a fun in a variable, call it.
%%   compose/2            -- call_fun2: higher-order; apply a fun to a value.
%%   apply_local/2        -- erlang:apply/2 with a fun target (call_ext_only).
%%   badfun_raises/0      -- error:badfun raised when non-fun is called.
%%   apply_nonfun/0       -- erlang:apply/2 with a non-fun -> error:{badfun, _}.
%%   apply_badarity/0     -- erlang:apply/2 with a wrong-arity fun -> error:{badarity, _}.
-module(fun_call_test).
-export([make_fun/0, make_fun_env/1, call_local_fun/1,
         compose/2, apply_local/2, apply_sequence/3, apply_one/3, apply_observe/2, badfun_raises/0,
         apply_nonfun/0, apply_badarity/0, tail_retire_apply/3, tail_park/0]).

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
%% Uses erlang:apply/2 to call a fun with a runtime argument list.
%% The compiler emits call_ext_only to erlang:apply/2 (the call ends the
%% function); the apply opcode is apply/3's lowering, not this one.
apply_local(Fun, Args) ->
    erlang:apply(Fun, Args).

%% badfun_raises/0
%% Calling a non-fun should raise error:{badfun, NotAFun}.
%% The catch pattern asserts the exact class and reason and returns the
%% `badfun_caught` marker (apply_nonfun/0 below returns the pair itself).
badfun_raises() ->
    try
        NotAFun = 42,
        NotAFun()
    catch
        error:{badfun, _} -> badfun_caught
    end.

%% apply_nonfun/0
%% erlang:apply/2 with a non-fun target raises error:{badfun, NotAFun}.
%% This is the apply badarg contract DREAM's apply path mirrors from OTP
%% bif.c apply_2. Returns the caught {Class, Reason} so the differential
%% oracle can assert the exact class and reason against C BEAM.
%% Verified OTP 28.3: erlang:apply(42, []) -> error:{badfun, 42}.
apply_nonfun() ->
    NotAFun = 42,
    try erlang:apply(NotAFun, [])
    catch
        Class:Reason -> {Class, Reason}
    end.

%% apply_badarity/0
%% erlang:apply/2 with a fun applied at the wrong arity raises
%% error:{badarity, {Fun, Args}}. Verified OTP 28.3:
%% erlang:apply(fun(X) -> X end, [1, 2]) -> error:{badarity, {Fun, [1, 2]}}.
%% The oracle asserts the class and the reason tag; the fun term inside the
%% reason tuple is opaque and not pinned.
apply_badarity() ->
    F = fun(X) -> X end,
    try erlang:apply(F, [1, 2])
    catch
        error:{badarity, _} -> badarity_caught
    end.

%% Keep one opaque selected argument resident across dynamic provider calls.
apply_one(Module, Function, Value) ->
    apply(Module, Function, [Value]).

%% Observe the same caller mailbox after the actual selected external call.
apply_observe(Fun, Args) ->
    Outcome = try apply(Fun, Args) of
        Value -> {return, Value}
    catch Class:Reason -> {raise, Class, Reason}
    end,
    {Outcome, observed_messages([])}.

observed_messages(Acc) ->
    receive Message -> observed_messages([Message | Acc])
    after 0 -> lists:reverse(Acc)
    end.

%% Keep the cold argument in an allocated frame across a call, then retire
%% that frame irrevocably when the dynamic target enters tail_park/0.
tail_retire_apply(Cold, Module, Function) ->
    hold(Module),
    hold(Cold),
    apply(Module, Function, []).

hold(Value) -> Value.

tail_park() ->
    receive stop -> ok end.

%% Repeated calls share one live process and VM, including VM-global counters.
apply_sequence(_Fun, _Args, 0) -> [];
apply_sequence(Fun, Args, Count) ->
    Value = apply(Fun, Args),
    [Value | apply_sequence(Fun, Args, Count - 1)].
