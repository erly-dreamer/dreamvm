-module(ct_hooks_cth).
-export([id/1, init/2, terminate/1]).
-export([pre_init_per_suite/3, post_init_per_suite/4,
         pre_end_per_suite/3, post_end_per_suite/4,
         pre_init_per_group/4, post_init_per_group/5,
         pre_end_per_group/4, post_end_per_group/5,
         pre_init_per_testcase/4, post_init_per_testcase/5,
         pre_end_per_testcase/4, post_end_per_testcase/5,
         on_tc_fail/4, on_tc_skip/4]).

rec(Tag) -> rec(Tag, undefined).
rec(Tag, Extra) ->
    case Extra of
        undefined -> io:format(user, "CTH ~p~n", [Tag]);
        _ -> io:format(user, "CTH ~p ~p~n", [Tag, Extra])
    end.

id(_Opts) -> ct_hooks_cth.
init(Id, Opts) -> rec(init, Id), {ok, Opts}.
terminate(_State) -> rec(terminate), ok.

pre_init_per_suite(S,Cfg,St) -> rec(pre_init_per_suite, S), {Cfg, St}.
post_init_per_suite(S,_Cfg,Ret,St) -> rec(post_init_per_suite, S), {Ret, St}.
pre_end_per_suite(S,Cfg,St) -> rec(pre_end_per_suite, S), {Cfg, St}.
post_end_per_suite(S,_Cfg,Ret,St) -> rec(post_end_per_suite, S), {Ret, St}.

pre_init_per_group(_S,G,Cfg,St) -> rec(pre_init_per_group, G), {Cfg, St}.
post_init_per_group(_S,G,_Cfg,Ret,St) -> rec(post_init_per_group, G), {Ret, St}.
pre_end_per_group(_S,G,Cfg,St) -> rec(pre_end_per_group, G), {Cfg, St}.
post_end_per_group(_S,G,_Cfg,Ret,St) -> rec(post_end_per_group, G), {Ret, St}.

pre_init_per_testcase(_S,TC,Cfg,St) -> rec(pre_init_per_testcase, TC), {Cfg, St}.
post_init_per_testcase(_S,TC,_Cfg,Ret,St) -> rec(post_init_per_testcase, TC), {Ret, St}.
pre_end_per_testcase(_S,TC,Cfg,St) -> rec(pre_end_per_testcase, TC), {Cfg, St}.
post_end_per_testcase(_S,TC,_Cfg,Ret,St) -> rec(post_end_per_testcase, TC), {Ret, St}.

on_tc_fail(_S,TC,_Reason,St) -> rec(on_tc_fail, TC), St.
on_tc_skip(_S,TC,_Reason,St) -> rec(on_tc_skip, TC), St.
