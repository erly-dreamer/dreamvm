%% Local spawn_opt/4 admission and option semantics against pinned OTP.
-module(selected_spawn_opt_oracle).
-export([run/0, reference_words/0, child/1, heap_floor_child/1, idle/0]).

child(Parent) ->
    receive
        go -> Parent ! {child_done, self()}
    end.

idle() -> ok.

heap_floor_child(Parent) ->
    {garbage_collection, Options} = erlang:process_info(self(), garbage_collection),
    Parent ! {heap_floor, self(), heap_floor_value(Options)}.

heap_floor_value([{min_heap_size, Value} | _]) -> Value;
heap_floor_value([_ | Rest]) -> heap_floor_value(Rest).

heap_floor(Options) ->
    {Pid, Ref} = erlang:spawn_opt(?MODULE, heap_floor_child, [self()],
                                [monitor | Options]),
    Value = receive
        {heap_floor, Pid, Minimum} -> Minimum
    after 5000 -> timeout
    end,
    Down = receive
        {'DOWN', Ref, process, Pid, normal} -> down
    after 5000 -> timeout
    end,
    {Value, Down}.

heap_floors() ->
    Ordinary = [heap_floor([{min_heap_size, N}]) || N <- [0, 12, 233, 234, 777, 4000000]],
    Repeated = heap_floor([{min_heap_size, 4000}, {min_heap_size, 234}]),
    Prior = erlang:system_flag(min_heap_size, 610),
    Raised = try heap_floor([{min_heap_size, 234}])
             after erlang:system_flag(min_heap_size, Prior)
             end,
    {Ordinary, Repeated, Raised}.

observed(Options, Tag) ->
    {Pid, Ref} = erlang:spawn_opt(?MODULE, child, [self()], [monitor | Options]),
    {links, Links} = erlang:process_info(self(), links),
    Linked = lists:member(Pid, Links),
    Pid ! go,
    Done = receive
        {child_done, Pid} -> done
    after 5000 -> timeout
    end,
    Down = receive
        {Tag, Ref, process, Pid, normal} -> down
    after 5000 -> timeout
    end,
    {Linked, Done, Down}.

badarg(Fun) ->
    try Fun() of
        _ -> accepted
    catch
        error:badarg -> badarg;
        error:system_limit -> system_limit
    end.

alias_after_demonitor(Mode) ->
    {Pid, Ref} = erlang:spawn_opt(?MODULE, child, [self()],
                                  [{monitor, [{alias, Mode}]}]),
    WasActive = erlang:demonitor(Ref, [info]),
    {message_queue_len, Before} = erlang:process_info(self(), message_queue_len),
    Ref ! {alias_ping, Mode},
    %% The marker from this sender follows any accepted alias signal.
    self() ! alias_probe_end,
    receive alias_probe_end -> ok end,
    {message_queue_len, After} = erlang:process_info(self(), message_queue_len),
    Delivered = After =:= Before + 1,
    Pid ! go,
    Done = receive
        {child_done, Pid} -> done
    after 5000 -> timeout
    end,
    {WasActive, Delivered, Done}.

reference_words() ->
    {_, Ordinary} = erlang:spawn_opt(?MODULE, idle, [], [monitor]),
    {_, Alias} = erlang:spawn_opt(?MODULE, idle, [],
                                  [{monitor, [{alias, demonitor}]}]),
    {self(), Ordinary, Alias}.

run() ->
    Basic = observed([link], 'DOWN'),
    Tagged = observed([{link, [priority]},
                       {monitor, [priority, {alias, demonitor}, {tag, tagged}]}],
                      tagged),
    Scalars = observed([{min_heap_size, 233},
                        {min_bin_vheap_size, 464},
                        {fullsweep_after, 7},
                        {priority, low},
                        {message_queue_data, off_heap},
                        {async_dist, true},
                        {max_heap_size,
                         #{size => 10000, kill => false,
                           error_logger => false,
                           include_shared_binaries => true}},
                        {scheduler, 0}], 'DOWN'),
    Invalid = {badarg(fun() ->
                          erlang:spawn_opt(?MODULE, idle, [], [{priority, unknown}])
                      end),
               badarg(fun() ->
                          erlang:spawn_opt(?MODULE, idle, [], [monitor | bad_tail])
                      end),
               badarg(fun() ->
                          erlang:spawn_opt(?MODULE, idle, [],
                                           [{monitor, [{alias, bad}]}])
                      end)},
    AliasLifetime = {alias_after_demonitor(demonitor),
                     alias_after_demonitor(reply_demonitor),
                     alias_after_demonitor(explicit_unalias)},
    {Basic, Tagged, Scalars, Invalid, AliasLifetime, heap_floors()}.
