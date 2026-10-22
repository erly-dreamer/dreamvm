%% Keep the original opaque term in the caller Y bank across the sole
%% external call. The child has only local recursion and returns that term.
-module(jit_machine_child).
-export([hold/2, run/2, scalar_entry/1, scalar_run/2, scalar_parent/1,
         plain_return/1, plain_return_entry/1, plain_return_run/1,
         plain_call_entry/1, plain_call/1]).

hold(N, T) ->
    _ = rec_hold:hold(N, T),
    T.

%% The harness leaves this prefix interpreted so the real child starts near
%% the end of an actual slot. Equality reads both values inside the process.
run(N, T) ->
    _ = burn(3900),
    R = hold(N, T),
    true = R =:= T,
    R.

burn(0) -> ok;
burn(N) -> burn(N - 1).

%% A local incoming call admits the integer caller before its external call.
scalar_entry(Acc) -> scalar_run(1, Acc).

scalar_run(0, Acc) -> Acc;
scalar_run(N, Acc) when is_integer(N), N > 0 ->
    scalar_run(N - 1, jit_callext_b:add(Acc, N)).

%% Bytecode builds boxed Y parents before the child reaches the Small bank.
%% The native child's Return must leave those opaque parents unpopped.
scalar_parent(N) when N =:= 576460752303423487 -> N;
scalar_parent(N) when is_integer(N) ->
    scalar_parent(N - 1) + N.

%% Even guard-free heads have their original unpaid entry Label before the
%% charged Return or Call. The cold bank guard stops at that genuine Label.
plain_return(N) -> N.
plain_return_entry(N) -> plain_return_run(N).
plain_return_run(N) -> ?MODULE:plain_return(N) + 1.

plain_call_entry(N) -> plain_call(N).
plain_call(N) -> plain_cycle(N).
plain_cycle(0) -> 0;
plain_cycle(N) when is_integer(N), N > 0 -> plain_call(N - 1).
