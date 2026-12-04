%% Generation 1 of the on_load target of fun_order_probe.erl
%% (dream_fun_term_order_diff). Both generations declare
%% -module(fun_order_onload), so no fun_order_onload.beam exists to autoload.
%% Its on_load makes, calls and spawns funs of its own code, whose fun entry a
%% purged load of the same code created.
-module(fun_order_onload).
-export([generation/0]).
-on_load(init/0).

init() ->
    F = fun() -> {on_load_fun, 1} end,
    Parent = self(),
    Child = spawn(fun() -> Parent ! {spawned_fun, self(), generation()} end),
    %% A missing child completion must fail the load loudly: the recorded
    %% pair is a published oracle row, not a best-effort diagnostic.
    Spawned = receive {spawned_fun, Child, G} -> G
              after 5000 -> erlang:error(on_load_child_missing)
              end,
    persistent_term:put(fun_order_onload, {F(), Spawned}),
    ok.

generation() ->
    1.
