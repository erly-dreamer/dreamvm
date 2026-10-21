%% BEAM side of the dist_send_path benchmark.
%%
%% Regenerate dist_send_bench.beam with the pinned OTP:
%%   erlc +deterministic -o crates/dreamvm-node/benches/dist_send_path \
%%       crates/dreamvm-node/benches/dist_send_path/dist_send_bench.erl
%%
%% `serve/0` runs on the receiving node. The other entry points run on the
%% sending node and return when the workload is complete, which is how the
%% harness knows to stop the clock.
-module(dist_send_bench).

-export([serve/0, pingpong/2, flood/2, mixed/2, multi_peer_isolation/3]).

-define(SERVER, bench_server).
-define(TICK_EVERY, 64).

%% A trapping echo and counting sink registered as `bench_server`.
serve() ->
    register(?SERVER, self()),
    process_flag(trap_exit, true),
    loop(0).

loop(Count) ->
    receive
        {ping, From} ->
            From ! pong,
            loop(Count);
        {hello, From} ->
            From ! {server, self()},
            loop(Count);
        {msg, _} ->
            loop(Count + 1);
        {done, From} ->
            From ! {done, Count},
            loop(Count);
        {'EXIT', _, _} ->
            loop(Count)
    end.

%% N request/reply round trips.
pingpong(Peer, N) ->
    pingpong_loop({?SERVER, Peer}, N).

pingpong_loop(_Server, 0) ->
    ok;
pingpong_loop(Server, N) ->
    Server ! {ping, self()},
    receive
        pong -> ok
    end,
    pingpong_loop(Server, N - 1).

%% N small one-way messages, then a count check.
flood(Peer, N) ->
    Server = {?SERVER, Peer},
    flood_loop(Server, 1, N),
    finish(Server, N).

flood_loop(_Server, I, N) when I > N ->
    ok;
flood_loop(Server, I, N) ->
    Server ! {msg, I},
    flood_loop(Server, I + 1, N).

%% N messages with an exit/2 to the trapping receiver every ?TICK_EVERY sends.
mixed(Peer, N) ->
    Server = {?SERVER, Peer},
    Server ! {hello, self()},
    R =
        receive
            {server, Pid} -> Pid
        end,
    mixed_loop(R, 1, N),
    finish(Server, N).

mixed_loop(_R, I, N) when I > N ->
    ok;
mixed_loop(R, I, N) ->
    R ! {msg, I},
    case I rem ?TICK_EVERY of
        0 -> exit(R, tick);
        _ -> ok
    end,
    mixed_loop(R, I + 1, N).

%% Request/reply round trips to PeerC while streaming multi-fragment large binaries to PeerB.
multi_peer_isolation(PeerB, PeerC, N) ->
    ServerB = {?SERVER, PeerB},
    ServerC = {?SERVER, PeerC},
    spawn_link(fun() -> large_sender_loop(ServerB, N) end),
    pingpong_loop(ServerC, N).

large_sender_loop(_Server, 0) ->
    ok;
large_sender_loop(Server, N) ->
    Server ! {msg, <<0:262144>>},
    large_sender_loop(Server, N - 1).

finish(Server, N) ->
    Server ! {done, self()},
    receive
        {done, N} -> ok
    end.
