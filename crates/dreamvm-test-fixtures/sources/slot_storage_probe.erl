%% slot_storage_probe.erl -- workloads that read and build process storage
%% inside one scheduler slot, so a law can count what each operation costs the
%% storage qualification layer.
%%
%%   hop(N)   a token crosses between two processes N times (ring hop)
%%   call(N)  N request and reply round trips with a server (gen_server call)
%%   junk(N)  N messages sent to self and left queued
%%   selp(N)  junk(N), then a selective receive past all of them
%%   cons(N)  a list of N cells built by recursion
-module(slot_storage_probe).
-export([hop/1, call/1, junk/1, selp/1, cons/1]).

hop(N) ->
    Peer = spawn(fun peer/0),
    hop_loop(Peer, N).

hop_loop(Peer, 0) ->
    Peer ! stop,
    ok;
hop_loop(Peer, N) ->
    Peer ! {token, self(), N},
    receive
        {token, Peer, N} -> hop_loop(Peer, N - 1)
    end.

peer() ->
    receive
        {token, From, N} ->
            From ! {token, self(), N},
            peer();
        stop ->
            ok
    end.

call(N) ->
    Server = spawn(fun server/0),
    call_loop(Server, N, 0).

call_loop(Server, 0, Sum) ->
    Server ! stop,
    Sum;
call_loop(Server, N, Sum) ->
    Ref = make_ref(),
    Server ! {call, self(), Ref, N},
    receive
        {Ref, Reply} -> call_loop(Server, N - 1, Sum + Reply)
    end.

server() ->
    receive
        {call, From, Ref, Request} ->
            From ! {Ref, Request + 1},
            server();
        stop ->
            ok
    end.

junk(N) ->
    send_junk(N),
    ok.

selp(N) ->
    send_junk(N),
    self() ! {wanted, N},
    receive
        {wanted, Value} -> Value
    end.

send_junk(0) -> ok;
send_junk(N) ->
    self() ! {junk, N},
    send_junk(N - 1).

cons(N) -> cons(N, []).

cons(0, Acc) -> length(Acc);
cons(N, Acc) -> cons(N - 1, [N | Acc]).
