%% Primitive 3-process distillation of the gen:call-reply-vs-linked-EXIT
%% scheduler ordering. Mirrors: a "supervisor" S (trap_exit, linked to P);
%% a "worker" P that on {stop, From} replies to the caller THEN exits (the
%% gen:reply-before-system_terminate shape); and the caller C (= run/0's
%% process) which monitors P, stops it, waits for the reply + DOWN, then makes
%% a SYNCHRONOUS query to S (the which_children analogue). The discriminant is
%% whether S has processed P's EXIT (and would have "restarted") before it
%% answers C's query.
-module(sched_stop_order).
-export([run/0]).

run() ->
    C = self(),
    S = spawn(fun() -> server_init(C) end),
    receive {server_ready, S} -> ok end,
    P = spawn(fun() -> worker_init(C) end),
    receive {worker_ready, P} -> ok end,
    %% Establish the S<->P link from S's side (S traps exit).
    S ! {link_to, P},
    receive {linked, P} -> ok end,
    %% C monitors P (proc_lib:stop's monitor).
    R = monitor(process, P),
    %% Stop P: it replies {stopped,P} (gen:reply) then exit(normal)
    %% (system_terminate). Both happen in P's final slot.
    P ! {stop, C},
    receive {stopped, P} -> ok end,
    receive {'DOWN', R, process, P, _} -> ok end,
    %% Synchronous query to S (which_children): does S report it saw the EXIT?
    S ! {which, C},
    receive {which_reply, SawExit} -> SawExit end.

server_init(Parent) ->
    process_flag(trap_exit, true),
    Parent ! {server_ready, self()},
    server_loop(Parent, false).

server_loop(Parent, SawExit) ->
    receive
        {link_to, P} ->
            link(P),
            Parent ! {linked, P},
            server_loop(Parent, SawExit);
        {'EXIT', _P, _Reason} ->
            server_loop(Parent, true);
        {which, From} ->
            From ! {which_reply, SawExit},
            server_loop(Parent, SawExit)
    end.

worker_init(Parent) ->
    Parent ! {worker_ready, self()},
    receive
        {stop, From} ->
            From ! {stopped, self()},
            exit(normal)
    end.
