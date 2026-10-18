%% max_heap_size charges an on-heap mailbox the way OTP does. Queued on-heap
%% words enter the young-generation usage, and the max_heap_size check adds
%% the prospective young heap block on top of that usage, so a parked
%% receiver whose only live data is its mailbox dies at an explicit
%% collection once roughly twice the queued words exceed the limit, well
%% before the words alone do. An off-heap mailbox stays outside the limit.
%%
%% Limit 8192 words, 200-word messages. Fifteen messages (3000 words) leave
%% OTP's estimate under the limit, thirty (6000 words) push it over, and
%% thirty off-heap messages contribute nothing. Each liveness query gives the
%% parked receiver a system request boundary; the explicit collection is what
%% runs the check, since a parked receiver never collects on its own.
%%
%% OTP authority: erts/emulator/beam/erl_gc.c young_gen_usage (attached
%% on-heap message words counted once, off-heap ignored), the max_heap_size
%% blocks in minor_collection and major_collection (usage plus the next heap
%% block), and has_reached_max_heap_size; erl_message.c
%% erts_alloc_message_heap_state for the off-heap fragment placement.
-module(max_heap_size_mailbox_accounting).
-export([run/0, park/0, shared_nonliteral/0, shared_nonliteral_cross_home/0, shared_receiver/1, shared_receiver_on_home/2]).

run() ->
    {probe(8192, on_heap, 15),
     probe(8192, on_heap, 30),
     probe(8192, off_heap, 30)}.

park() ->
    receive
        stop -> ok
    end.

probe(Limit, Mode, Count) ->
    Options = [
        {max_heap_size,
         #{size => Limit, kill => true, error_logger => false}},
        {message_queue_data, Mode}
    ],
    Pid = spawn_opt(?MODULE, park, [], Options),
    Monitor = erlang:monitor(process, Pid),
    fill_stepwise(Pid, Count),
    _ = try erlang:garbage_collect(Pid)
        catch
            _:_ -> false
        end,
    verdict(Monitor, Pid).

fill_stepwise(Pid, Count) ->
    Message = lists:duplicate(100, 0),
    fill_stepwise(Pid, Count, Message).

fill_stepwise(_Pid, 0, _Message) ->
    ok;
fill_stepwise(Pid, Count, Message) ->
    Pid ! Message,
    _ = erlang:is_process_alive(Pid),
    fill_stepwise(Pid, Count - 1, Message).

verdict(Monitor, Pid) ->
    case erlang:is_process_alive(Pid) of
        true ->
            true = erlang:exit(Pid, kill),
            receive
                {'DOWN', Monitor, process, Pid, killed} -> alive
            after 5000 ->
                cleanup_timeout
            end;
        false ->
            receive
                {'DOWN', Monitor, process, Pid, Reason} -> Reason
            after 5000 ->
                down_timeout
            end
    end.

%% Ordinary local send flat-copies a nonliteral child on every incoming edge.
%% The receiver reports its identity before its reply copies the values again.
shared_nonliteral() ->
    shared_nonliteral(default).

shared_nonliteral_cross_home() ->
    0 = process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    shared_nonliteral(2).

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
