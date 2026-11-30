%% Reduced repro for the JIT-side dialyzer PLT miscompile: a heap-exit
%% (TestHeap shortfall) inside a body-recursive builder that calls a small
%% guarded same-module constructor must resume with the ORIGINAL argument
%% registers. The dialyzer failure shape is erl_types:tuple_tags/1's
%% comprehension `[t_atom(A) || A <- Set]` crashing because t_atom/1 was
%% re-entered with its own RESULT (`{c,atom,[alias],unknown}`) in X0 after a
%% mid-region heap exit -- a value corrupted by exactly one extra wrap level.
%%
%% wrap/1 mirrors erl_types:t_atom/1 (is_atom guard, cons + 4-tuple build);
%% wrap_all/1 mirrors the comprehension's compiled shape (pending cons across
%% a same-module call, body recursion). check/2 drives it hot (the JIT
%% hotness threshold is single-digit) and long enough that heap checks fail
%% at many different instruction offsets, then verifies the result has one
%% exactly single-wrapped element per input element.
-module(jit_heap_exit_call_args).
-export([check/2, wrap_all/1, wrap/1, warm/1]).

wrap(A) when is_atom(A) -> {c, atom, [A], unknown}.

wrap_all([]) -> [];
wrap_all([A | T]) -> [wrap(A) | wrap_all(T)].

%% Warm wrap/1 first (so a later wrap_all head may native-call it), then
%% wrap_all/1, past the JIT hotness threshold.
warm(0) ->
    ok;
warm(N) ->
    {c, atom, [alias], unknown} = wrap(alias),
    [_ | _] = wrap_all([alias, alias]),
    warm(N - 1).

check(0, _Len) ->
    ok;
check(Rounds, Len) ->
    L = lists:duplicate(Len, alias),
    case bad_elem(wrap_all(L), 0) of
        {none, Len} -> check(Rounds - 1, Len);
        {none, Got} -> {wrong_length, Got, Len};
        Bad -> Bad
    end.

bad_elem([], I) -> {none, I};
bad_elem([{c, atom, [alias], unknown} | T], I) -> bad_elem(T, I + 1);
bad_elem([E | _], I) -> {bug, I, E}.
