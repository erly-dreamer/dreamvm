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
-export([run/0, park/0]).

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
