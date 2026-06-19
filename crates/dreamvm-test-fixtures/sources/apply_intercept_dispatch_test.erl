%% apply_intercept_dispatch_test: the value proof for the dynamic-apply
%% intercept-dispatch consolidation (one `dispatch_resolved_mfa` choke-point
%% for direct CallExt + the dynamic Apply / ApplyLast / call_fun / apply/{2,3}
%% sites).
%%
%% Before the consolidation the dynamic-apply sites hand-rolled a SHORTER
%% intercept chain over the term-only `*_for_apply` shadows, so the trapping
%% families (`erlang:hibernate/3`) and the module-level `code:*` intercept were
%% unreachable via apply -- `apply(erlang, hibernate, [M,F,A])` and
%% `apply(code, {soft_purge,purge}, [Mod])` fell through to a doomed autoload /
%% `undef`, a silent BEAM-compat divergence (the shell / erpc / release_handler
%% all route through apply). The higher-order maps:iterator/2 fun-comparator
%% form was a latent-but-free gap on the same path.
%%
%% Each pair calls the SAME MFA via a direct call and via apply; a green
%% differential proves apply now routes through the identical dispatch chain.
%%
%% OTP 29.0.1 oracle (verified live, `erlc` + `erl -noshell`):
%%   direct_iter/0       -> [3,2,1]   apply_iter/0       -> [3,2,1]
%%   direct_softpurge/0  -> true      apply_softpurge/0  -> true
%%   direct_purge/0      -> false     apply_purge/0      -> false
%%   direct_hibernate_badarg/0 -> badarg
%%   apply_hibernate_badarg/0  -> badarg
-module(apply_intercept_dispatch_test).
-export([
    direct_iter/0,
    apply_iter/0,
    direct_softpurge/0,
    apply_softpurge/0,
    direct_purge/0,
    apply_purge/0,
    direct_hibernate_badarg/0,
    apply_hibernate_badarg/0
]).

map() -> #{1 => 10, 2 => 20, 3 => 30}.

%% Descending comparator: fun Order routes maps:iterator/2 to the HO BIF table.
cmp() -> fun(A, B) -> A >= B end.

walk(Iter, Acc) ->
    case maps:next(Iter) of
        none -> lists:reverse(Acc);
        {K, _V, Next} -> walk(Next, [K | Acc])
    end.

%% maps:iterator/2 (fun Order): the higher-order form. Direct vs apply must
%% visit keys in the same order (descending: [3,2,1]).
direct_iter() -> walk(maps:iterator(map(), cmp()), []).
apply_iter() -> walk(apply(maps, iterator, [map(), cmp()]), []).

%% code:soft_purge/1: the module-level `code:*` intercept. On a never-loaded
%% module there is no old generation, so OTP answers `true`. Pre-consolidation
%% the apply form fell through to undef/autoload.
direct_softpurge() -> code:soft_purge(no_such_mod_xyz).
apply_softpurge() -> apply(code, soft_purge, [no_such_mod_xyz]).

%% code:purge/1: brutal purge. `false` when no process held old code (and the
%% module has no old generation). Same intercept gap as soft_purge via apply.
direct_purge() -> code:purge(no_such_mod_xyz).
apply_purge() -> apply(code, purge, [no_such_mod_xyz]).

%% erlang:hibernate/3 (the trapping family): a successful hibernate discards the
%% stack and re-enters via apply(M,F,A) on the next message -- which cannot be
%% observed as a synchronous return value. A malformed call (`A` not a proper
%% arg list) instead raises `badarg` synchronously, which IS observable.
%% Pre-consolidation the apply form raised `undef` (hibernate is not a
%% registered BIF and the apply chain never reached `try_intercept_hibernate`);
%% post-consolidation it must raise `badarg` exactly like the direct call.
%% Both wrap the call in a catch so the badarg surfaces as the atom `badarg`.
direct_hibernate_badarg() ->
    try
        erlang:hibernate(foo, bar, baz),
        no_raise
    catch
        error:badarg -> badarg
    end.

apply_hibernate_badarg() ->
    try
        apply(erlang, hibernate, [foo, bar, baz]),
        no_raise
    catch
        error:badarg -> badarg
    end.
