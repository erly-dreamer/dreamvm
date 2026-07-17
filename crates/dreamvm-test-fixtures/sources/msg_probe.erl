%% Cross-node message-order probe for the pillar-2 link-fault dogfood.
%%
%% `start/0` registers a collector process that records every `{collect, Item}`
%% it receives, in receive order. `send_n/1` sends integers `1..N` to the peer's
%% collector (the peer is discovered with `nodes/0`, so no node argument has to
%% cross from Rust). `collected/0` reads the recorded order back.
%%
%% Uses only core BIFs (`spawn/1`, `register/2`, `self/0`, `!`, `nodes/0`, `++`),
%% so it loads on a bare DREAM VM with no OTP code path.
-module(msg_probe).
-export([start/0, collected/0, send_n/1]).

start() ->
    Pid = spawn(fun() -> loop([]) end),
    register(msg_probe_collector, Pid),
    ok.

loop(Acc) ->
    receive
        {collect, Item} ->
            loop(Acc ++ [Item]);
        {get, From} ->
            From ! {collected, Acc},
            loop(Acc)
    end.

collected() ->
    msg_probe_collector ! {get, self()},
    receive
        {collected, List} -> List
    after 2000 ->
        timeout
    end.

send_n(N) ->
    [Peer | _] = nodes(),
    send_to(Peer, 1, N).

send_to(_Peer, I, N) when I > N ->
    ok;
send_to(Peer, I, N) ->
    {msg_probe_collector, Peer} ! {collect, I},
    send_to(Peer, I + 1, N).
