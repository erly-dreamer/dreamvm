%% Reduced repro for the SECOND JIT-side dialyzer PLT miscompile: a use-after-
%% free of a recursion call-out's pinned literals.
%%
%% Root cause: `insert_compiled_with_siblings` drained a recursion entry's whole
%% `_native_callees` list into per-`(module,name,arity)` cache entries. That list
%% mixes SCC siblings (which DO want their own cache entry) with non-member
%% CALL-OUTS. When TWO distinct recursion SCCs share a call-out target, each
%% compiles its OWN native copy of that callee (distinct code + pinned literals),
%% and the second copy's insert DROPPED the first while the first SCC's native
%% code still dereferenced its pinned literals via a baked `FuncId` -- a dangling
%% `*const Term` in `shim_put_tuple` (observed in dialyzer as an `erl_types`
%% `#c{}` record built from nil/garbage fields: `case_clause {[],[],[],[]}`).
%%
%% wrap/1 mirrors erl_types:t_atom/1: a guarded same-module constructor whose
%% put_tuple2 elements are ATOM LITERALS (`tag`/`marker`/`done`), so the compiled
%% call-out copy pins those literals. list_a/1 and list_b/1 are two structurally
%% identical `[wrap(A) || A <- L]` comprehensions -- two self-recursion SCCs that
%% BOTH call wrap/1, so both compile a wrap/1 call-out copy under the same key.
%% warm/1 drives every function hot (the JIT hotness threshold is single-digit),
%% and each `wrap_all`-style pass compiles fresh pinned-literal boxes that reuse
%% the dropped copy's freed storage. check/2 then scans every produced element:
%% before the fix at least one wrap tuple carries a corrupted (freed) literal.
-module(jit_shared_callout_literals).
-export([check/2, warm/1, wrap/1, call_wrap/1, list_a/1, list_b/1]).

wrap(A) when is_atom(A) -> {tag, marker, A, done}.

%% Bytecode wrapper for generated-release AOT certification. The wrapper stays
%% interpreted and reaches the retained wrap/1 entry through a local call.
call_wrap(A) ->
    wrap(A).

list_a([]) -> [];
list_a([A | T]) -> [wrap(A) | list_a(T)].

list_b([]) -> [];
list_b([A | T]) -> [wrap(A) | list_b(T)].

%% Warm both SCCs (and wrap/1) past the hotness threshold so both compile and
%% collide on the shared call-out key.
warm(0) ->
    ok;
warm(N) ->
    [_ | _] = list_a([leaf, leaf]),
    [_ | _] = list_b([leaf, leaf]),
    warm(N - 1).

check(0, _Len) ->
    ok;
check(Rounds, Len) ->
    L = lists:duplicate(Len, leaf),
    case bad(list_a(L), 0) of
        none ->
            case bad(list_b(L), 0) of
                none -> check(Rounds - 1, Len);
                Bad -> Bad
            end;
        Bad ->
            Bad
    end.

bad([], _I) -> none;
bad([{tag, marker, leaf, done} | T], I) -> bad(T, I + 1);
bad([E | _], I) -> {bug, I, E}.
