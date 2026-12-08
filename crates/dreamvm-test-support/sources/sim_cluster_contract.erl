%% Multi-node deterministic simulation probe for `dreamvm_test::SimCluster`.
-module(sim_cluster_contract).
-export([start_responder/0, ping_peer/2, wait_virtual_timer/1, identity/0, echo_pid/1]).

start_responder() ->
    Pid = spawn(fun responder_loop/0),
    register(sim_peer_echo, Pid),
    ok.

responder_loop() ->
    receive
        {ping, From, Tag} ->
            From ! {pong, node(), Tag},
            responder_loop();
        stop ->
            ok
    end.

ping_peer(PeerNode, Tag) ->
    {sim_peer_echo, PeerNode} ! {ping, self(), Tag},
    receive
        {pong, Node, EchoTag} ->
            {pong, Node, EchoTag}
    after 150 ->
        partitioned
    end.

wait_virtual_timer(DelayMs) ->
    erlang:send_after(DelayMs, self(), fired),
    receive
        fired -> elapsed
    end.

identity() ->
    {node(), self()}.

echo_pid(Pid) ->
    {node(Pid), Pid}.
