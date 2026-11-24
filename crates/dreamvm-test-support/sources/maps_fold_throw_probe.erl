%% Probe for the maps:fold/3 intercept-drop wedge.
%%
%% supervisor:find_child_by_pid/2 calls
%%   try maps:fold(Fun, error, Db)
%%   catch throw:Child -> {ok, Child}
%%   end
%% where Fun throws when it finds the matching child. Dropping the
%% maps:fold/3 HO intercept regresses the c4/g1d supervisor tests
%% with `restart_timeout`. The throw-out-of-fold pattern is the
%% suspected wedge. This probe isolates the pattern: a single
%% maps:fold/3 with a throwing Fun, no supervisor, no gen_server.
%%
%% Expected (with intercept dropped): `{found, b, 2}` returned.
%% If the probe wedges or returns the wrong value, the wedge is
%% reproducible at the fold-with-throw level.
-module(maps_fold_throw_probe).
-export([run/0]).

run() ->
    M = #{a => 1, b => 2, c => 3},
    Fun = fun(K, V, _Acc) when K =:= b -> throw({found, K, V});
             (_K, _V, Acc) -> Acc
          end,
    try maps:fold(Fun, error, M)
    catch
        throw:Found -> Found
    end.
