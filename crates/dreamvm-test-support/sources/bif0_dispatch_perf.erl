%% Expected identities come from the original runtime through one real message,
%% never from a first result of the operation being compared. Graph stays in
%% the original run/3 frame throughout all calls and is returned completely.
-module(bif0_dispatch_perf).
-export([run/3]).

run(Mode, Rounds, Graph) ->
    receive
        {bif0_go, ExpectedPid, ExpectedNode} ->
            Count = case Mode of
                self -> self_loop(Rounds, ExpectedPid, 0);
                node -> node_loop(Rounds, ExpectedNode, 0);
                alternating -> alternating_loop(Rounds, ExpectedPid, ExpectedNode, 0);
                no_bif0 -> control_loop(Rounds, 0)
            end,
            {bif0_done, ExpectedPid, ExpectedNode, Count, Graph}
    end.

self_loop(0, _Pid, Count) -> Count;
self_loop(N, Pid, Count) ->
    Pid = self(),
    self_loop(N-1, Pid, Count+1).

node_loop(0, _Node, Count) -> Count;
node_loop(N, Node, Count) ->
    Node = node(),
    node_loop(N-1, Node, Count+1).

alternating_loop(0, _Pid, _Node, Count) -> Count;
alternating_loop(N, Pid, Node, Count) ->
    Pid = self(),
    Node = node(),
    alternating_loop(N-1, Pid, Node, Count+2).

control_loop(0, Count) -> Count;
control_loop(N, Count) -> control_loop(N-1, Count+1).
