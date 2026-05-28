%% G1d minimum-viable supervisor smoke driver: start_link only.
%%
%% Used to isolate whether supervisor:start_link/2 reaches the
%% gen_server enter_loop, independent of which_children / restart
%% machinery.
-module(g1d_sup_smoke).
-export([run/0]).

run() ->
    {ok, _SupPid} = g1_supervisor_drv:start_link(),
    pass.
