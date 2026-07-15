-module(remote_call_probe_helper).
-export([monitored_by/1, disconnect/1]).

monitored_by(Pid) ->
    erlang:process_info(Pid, monitored_by).

disconnect(Node) ->
    erlang:disconnect_node(Node).
