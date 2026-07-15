-module(remote_call_probe_helper).
-export([monitored_by/1, links/1, disconnect/1]).

monitored_by(Pid) ->
    erlang:process_info(Pid, monitored_by).

links(Pid) ->
    erlang:process_info(Pid, links).

disconnect(Node) ->
    erlang:disconnect_node(Node).
