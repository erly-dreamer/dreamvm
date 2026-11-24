%% Generation 2 of the reload/purge target driven by
%% convergence_fun_lifecycle.erl. Identical shape to
%% convergence_fun_gen_v1.erl with every generation marker bumped to 2, so a
%% result term names which generation actually ran.
-module(convergence_fun_gen).
-export([generation/0, make_local/0, make_external/0, linger/1]).

generation() ->
    2.

make_local() ->
    fun() -> {local_from_generation, 2} end.

make_external() ->
    fun ?MODULE:generation/0.

linger(Parent) ->
    Parent ! {lingering, self(), 2},
    receive
        stop -> {stopped, 2}
    end.
