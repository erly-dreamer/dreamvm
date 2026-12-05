%% GAP-14 regression pin: `ets:foldl/3` reached via a TAIL call, threading an
%% accumulator through a deep cross-module callback (`dict:store/3`) that forces
%% a slot-boundary GC mid-fold.
%%
%% This is the `dialyzer_codeserver:ets_dict_to_dict/1` shape that gates the
%% dialyzer PLT build (DT-4) and the analysis read path (DT-3):
%%   ets_dict_to_dict(Table) ->
%%       ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table).
%% In the real codeserver this conversion sits in its OWN function and the
%% `ets:foldl` is that function's tail call, which the compiler lowers to
%% `call_ext_last` (the helper itself is called normally by `get_contracts`
%% and `finalize_*`).
%%
%% Pre-fix the tail external-call HO-BIF arm (the loaded `call_ext_only`
%% form of `call_ext_last`) hand-rolled the
%% closure-entry frame handling: it popped the `APPLY_FUN_RETURN_SENTINEL` that
%% `setup_closure_entry` had just pushed and mistook it for the caller frame,
%% setting `resume_ip = closure_entry_ip`. On fold completion the sentinel
%% handler jumped back to the closure ENTRY instead of the caller, re-running the
%% closure head against the accumulator -- surfacing as `function_clause` /
%% `{badrecord, ...}` (the codeserver crash that blocked the PLT build). It also
%% never re-pushed the sentinel. The fix routes the arm through the shared
%% `ho_tail_apply_fun_call` helper (identical to the lists/maps tail arms).
%%
%% `via_wrapper/1` is the FAILING shape: the fold lives in `ets_dict_to_dict/1`
%% as that function's tail call (`call_ext_last`), reached from `via_wrapper/1`
%% by a normal call that continues with `ets:delete` and `dict:to_list`.
%% `inline/1` runs the identical fold INLINE (always passed) and guards the fix
%% from over-reach -- the inline path never hit the buggy tail arm.
%%
%% OTP 29.0.1 oracle (verified live):
%%   via_wrapper(N) -> the sorted [{K,V}] list, K=1..N, V=K*10
%%   inline(N)      -> identical
-module(ets_foldl_tail_call_resume_test).
-export([via_wrapper/1, inline/1]).

%% The fold in its OWN function, as that function's TAIL call (lowered to
%% `call_ext_last`). via_wrapper/1 invokes it with a normal call and continues
%% after it. Mirrors dialyzer_codeserver:ets_dict_to_dict/1 exactly.
ets_dict_to_dict(Table) ->
    ets:foldl(fun({K, V}, Dict) -> dict:store(K, V, Dict) end, dict:new(), Table).

mk_table(N) ->
    T = ets:new(t, [ordered_set]),
    lists:foreach(fun(I) -> ets:insert(T, {I, I * 10}) end, lists:seq(1, N)),
    T.

%% FAILING shape pre-fix: ets:foldl tail-called from a wrapper. The `dict:store`
%% callback allocates enough across the fold to force a slot-boundary GC between
%% callback invocations, exercising the parked-continuation resume path.
via_wrapper(N) ->
    T = mk_table(N),
    D = ets_dict_to_dict(T),
    ets:delete(T),
    lists:sort(dict:to_list(D)).

%% Control: identical fold INLINE (not via a tail-called wrapper). Always
%% passed; guards the fix from over-reaching into the inline dispatch arm.
inline(N) ->
    T = mk_table(N),
    D = ets:foldl(fun({K, V}, Dict) -> dict:store(K, V, Dict) end, dict:new(), T),
    ets:delete(T),
    lists:sort(dict:to_list(D)).
