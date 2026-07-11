-module(hostprobe).
-export([run/1]).
run(_) ->
    Names = [code_server, file_server_2, global_name_server, net_kernel, group_leader, rex, error_logger],
    [io:format("~p -> ~p~n", [N, whereis(N)]) || N <- Names],
    ok.
