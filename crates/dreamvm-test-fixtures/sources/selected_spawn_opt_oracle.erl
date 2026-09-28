%% Local spawn_opt/4 admission and option semantics against pinned OTP.
-module(selected_spawn_opt_oracle).
-export([run/0, child/1, idle/0]).

child(Parent) ->
    receive
        go -> Parent ! {child_done, self()}
    end.

idle() -> ok.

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
    {Basic, Tagged, Scalars, Invalid}.
