%% A local send copies a nonliteral child onto every incoming edge while
%% preserving value equality: a tuple holding the same list twice arrives as
%% two independent copies that still compare equal, and the receiver's reply
%% copies the values again. `erts_debug:same/2` and `erts_debug:flat_size/1`
%% witness the identities and sizes on both sides of the send.
%%
%% The mailbox-accounting behavior this module name once carried moved into
%% the differential test's own behavioral probe; these identity exports are
%% the surface `dream_max_heap_size_mailbox_diff` consumes.
-module(max_heap_size_mailbox_accounting).
-export([shared_nonliteral/0, shared_nonliteral_cross_home/0,
         shared_receiver/1, shared_receiver_on_home/2]).

shared_nonliteral() ->
    shared_nonliteral(default).

shared_nonliteral_cross_home() ->
    Prev = process_flag(scheduler, 1),
    Result = try
        1 = erlang:system_info(scheduler_id),
        shared_nonliteral(2)
    after
        %% Pin 0 is the caller's no-explicit-pin default; either value is
        %% accepted, and the call returns the pin this probe left behind,
        %% so a retained pin fails the probe itself.
        1 = process_flag(scheduler, Prev)
    end,
    Prev = process_flag(scheduler, Prev),
    Result.

shared_nonliteral(Home) ->
    List = lists:seq(1, 10),
    Message = {List, List},
    Source = {erts_debug:same(element(1, Message), element(2, Message)),
              erts_debug:flat_size(Message)},
    {Pid, Monitor} = case Home of
        default -> spawn_monitor(?MODULE, shared_receiver, [self()]);
        2 -> spawn_opt(?MODULE, shared_receiver_on_home, [self(), 2],
                       [monitor, {scheduler, 2}])
    end,
    receive {shared_ready, Pid} -> ok after 5000 -> error(shared_ready_timeout) end,
    Pid ! Message,
    Recipient = receive
        {shared_result, Pid, Result} -> Result
    after 5000 -> error(shared_result_timeout)
    end,
    receive
        {'DOWN', Monitor, process, Pid, normal} -> {Source, Recipient}
    after 5000 -> error(shared_down_timeout)
    end.

shared_receiver_on_home(Parent, ExpectedHome) ->
    ExpectedHome = erlang:system_info(scheduler_id),
    shared_receiver(Parent).

shared_receiver(Parent) ->
    Parent ! {shared_ready, self()},
    receive
        Message = {First, Second} ->
            Same = erts_debug:same(First, Second),
            Flat = erts_debug:flat_size(Message),
            Parent ! {shared_result, self(), {Same, Flat, First =:= Second, First, Second}}
    after 5000 -> error(shared_receive_timeout)
    end.
