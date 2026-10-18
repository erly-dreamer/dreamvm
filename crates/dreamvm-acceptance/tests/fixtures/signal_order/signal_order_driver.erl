%% Driver for the outbound remote-signal order differential.
%%
%% Every sender function runs on whichever node the harness `rpc`s it to, so
%% one source answers the question on a DREAM daemon and on a real C BEAM node,
%% and the two answers are directly comparable. The receiver is always a real
%% C BEAM node, so the observable is purely the order DREAM puts its signals on
%% the wire: it is read back from the receiver's mailbox, not from DREAM.
%%
%% OTP appends every remote signal to one per-connection queue inside the
%% calling BIF, so a process's signals reach a peer in program order. Each
%% sender issues its signals back to back, with no receive in between, so a
%% driver that drains by signal category instead of production order shows up.
%%
%% Each probe answers with a single ATOM holding the printed observation, so
%% the harness can compare it as text.
-module(signal_order_driver).

-export([arm/1, exit_then_send/2, send_then_exit/2, unlink_then_link/2,
         unlink_then_exit/2, link_then_exit/2, group_leader_then_send/2, exit_then_large_send/2,
         large_send_then_exit/2]).

-define(WAIT_MS, 10000).

%% ---------------------------------------------------------------------------
%% Receiver side (always C BEAM)
%% ---------------------------------------------------------------------------

%% A trapping receiver registered under its scenario tag. It records, in
%% arrival order, every exit signal, message, and monitor DOWN it observes.
arm(Tag) ->
    case whereis(Tag) of
        undefined ->
            Pid = spawn(fun() ->
                process_flag(trap_exit, true),
                loop([])
            end),
            true = register(Tag, Pid),
            armed;
        _Pid ->
            armed
    end.

loop(Seen) ->
    receive
        {hello, From} ->
            From ! {receiver, self()},
            loop(Seen);
        {ping, From} ->
            From ! pong,
            loop(Seen);
        {watch, Pid} ->
            erlang:monitor(process, Pid),
            loop(Seen);
        {collect, From, Ref} ->
            From ! {Ref, lists:reverse(Seen)},
            loop([]);
        {gl, From} ->
            From ! {gl_reply, group_leader()},
            loop(Seen);
        die ->
            exit(boom);
        {'EXIT', _Pid, Reason} ->
            loop([{exit, Reason} | Seen]);
        {'DOWN', _Ref, process, _Pid, Reason} ->
            loop([{down, Reason} | Seen]);
        Bin when is_binary(Bin) ->
            loop([{bin, byte_size(Bin)} | Seen]);
        Other ->
            loop([Other | Seen])
    end.

%% ---------------------------------------------------------------------------
%% Sender side (DREAM and C BEAM run the identical code)
%% ---------------------------------------------------------------------------

receiver(Node, Tag) ->
    {Tag, Node} ! {hello, self()},
    receive
        {receiver, Pid} -> Pid
    after ?WAIT_MS -> error(no_receiver)
    end.

observed(Node, Tag) ->
    Ref = make_ref(),
    {Tag, Node} ! {collect, self(), Ref},
    receive
        {Ref, Seen} -> summary(Seen)
    after ?WAIT_MS -> collect_timeout
    end.

summary(Term) ->
    list_to_atom(lists:flatten(io_lib:format("~w", [Term]))).

sync(R) ->
    R ! {ping, self()},
    receive
        pong -> ok
    after ?WAIT_MS -> error(no_pong)
    end.

%% EXIT2 then SEND. A trapping receiver sees the exit signal first.
exit_then_send(Node, Tag) ->
    R = receiver(Node, Tag),
    exit(R, first),
    R ! second,
    sync(R),
    observed(Node, Tag).

%% SEND then EXIT2.
send_then_exit(Node, Tag) ->
    R = receiver(Node, Tag),
    R ! first,
    exit(R, second),
    sync(R),
    observed(Node, Tag).

%% Linked and synced, then UNLINK_ID, LINK. The second link must survive: if
%% LINK reaches the peer first it is a duplicate and UNLINK_ID then drops it,
%% so the receiver's death never reaches this process.
unlink_then_link(Node, Tag) ->
    R = receiver(Node, Tag),
    process_flag(trap_exit, true),
    link(R),
    sync(R),
    unlink(R),
    link(R),
    sync(R),
    R ! die,
    receive
        {'EXIT', R, boom} -> exit_seen
    after 2000 -> no_exit
    end.

%% Linked and synced, then UNLINK_ID and death. The unlink is already on the
%% wire, so OTP sends no EXIT for the dropped link: the receiver sees only the
%% monitor DOWN (erts_proc_exit_handle_link skips an unlinking link).
unlink_then_exit(Node, Tag) ->
    Parent = self(),
    S = spawn(fun() ->
        R = receiver(Node, Tag),
        {Tag, Node} ! {watch, self()},
        link(R),
        sync(R),
        Parent ! synced,
        receive
            go -> ok
        end,
        unlink(R),
        exit(boom)
    end),
    receive
        synced -> ok
    after ?WAIT_MS -> error(no_sync)
    end,
    S ! go,
    timer:sleep(1000),
    observed(Node, Tag).

%% LINK and death in one slice. OTP sends DOP_LINK inside link/1, so the
%% receiver sees the link-death EXIT of the process that already died.
link_then_exit(Node, Tag) ->
    spawn(fun() ->
        R = receiver(Node, Tag),
        link(R),
        exit(boom)
    end),
    timer:sleep(1000),
    observed(Node, Tag).

%% The receiver reports its group leader after the message that follows the
%% group_leader/2 call. OTP delivers the new leader first.
group_leader_then_send(Node, Tag) ->
    R = receiver(Node, Tag),
    G = spawn(fun() ->
        receive
            stop -> ok
        end
    end),
    group_leader(G, R),
    R ! {gl, self()},
    receive
        {gl_reply, G} -> leader_is_new;
        {gl_reply, _Old} -> leader_is_old
    after ?WAIT_MS -> no_reply
    end.

%% The same inversion through the segmented prepared-send path.
exit_then_large_send(Node, Tag) ->
    R = receiver(Node, Tag),
    exit(R, first),
    R ! <<0:8388608>>,
    sync(R),
    observed(Node, Tag).

large_send_then_exit(Node, Tag) ->
    R = receiver(Node, Tag),
    R ! <<0:8388608>>,
    exit(R, second),
    sync(R),
    observed(Node, Tag).
