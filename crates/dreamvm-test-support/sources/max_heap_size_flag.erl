%% max_heap_size_flag: the observable max_heap_size and message_queue_data
%% settings surface, printed for a differential against the pinned OTP.
%%
%% OTP source: erl_gc.c erts_max_heap_size (option parsing) and
%% erts_max_heap_size_map (the returned map); bif.c process_flag_2 and
%% system_flag_2 (minimum-size badarg rules); erl_process.c
%% erts_parse_spawn_opts (spawn-time max_heap_size < min_heap_size badarg);
%% erl_bif_info.c process_info and system_info; erts_change_message_queue_management.
-module(max_heap_size_flag).
-export([run/1, process_flags/0, spawn_options/0, system_flags/0, kill/0,
         message_queue_data/0, report/0, park/0, log/2]).


process_flags() ->
    Default = process_flag(max_heap_size, 1000000),
    [Default,
     process_info(self(), max_heap_size),
     t(fun() -> process_flag(max_heap_size, 100) end),
     t(fun() -> process_flag(max_heap_size, -1) end),
     t(fun() -> process_flag(max_heap_size, 1 bsl 64) end),
     t(fun() -> process_flag(max_heap_size, #{kill => false}) end),
     t(fun() -> process_flag(max_heap_size, #{size => 5000000, kill => sometimes}) end),
     t(fun() -> process_flag(max_heap_size, #{size => 100}) end),
     t(fun() -> process_flag(max_heap_size, []) end),
     process_flag(max_heap_size, #{size => 5000000, kill => false, other => x}),
     process_info(self(), max_heap_size),
     process_flag(max_heap_size, #{size => 6000000, include_shared_binaries => true,
                                   error_logger => false}),
     %% The integer form takes the system default flags, not the previous ones.
     process_flag(max_heap_size, 7000000),
     process_info(self(), max_heap_size),
     process_flag(max_heap_size, 0),
     gc_entry(process_info(self(), garbage_collection)),
     process_info(self(), [max_heap_size, message_queue_data])].

spawn_options() ->
    [t(fun() -> spawn_opt(fun() -> ok end, [{max_heap_size, 100}]) end),
     t(fun() -> spawn_opt(fun() -> ok end, [{min_heap_size, 50}, {max_heap_size, 200}]) end),
     t(fun() -> spawn_opt(fun() -> ok end, [{min_heap_size, 5000}, {max_heap_size, 4000}]) end),
     t(fun() -> spawn_opt(fun() -> ok end, [{max_heap_size, #{kill => true}}]) end),
     t(fun() -> spawn_opt(fun() -> ok end, [{max_heap_size, -5}]) end),
     t(fun() -> spawn_opt(fun() -> ok end, [{message_queue_data, sideways}]) end),
     child_settings([{max_heap_size, #{size => 3000, error_logger => false}}]),
     child_settings([{max_heap_size, 300}, {message_queue_data, off_heap}]),
     child_settings([{message_queue_data, on_heap}]),
     child_settings([])].

system_flags() ->
    Info0 = erlang:system_info(max_heap_size),
    Gc0 = gc_entry(erlang:system_info(garbage_collection)),
    Old = erlang:system_flag(max_heap_size, #{size => 10000, kill => false}),
    Rows = try
        [Info0, Gc0, Old,
         erlang:system_info(max_heap_size),
         gc_entry(erlang:system_info(garbage_collection)),
         %% Existing processes keep their setting.
         process_info(self(), max_heap_size),
         %% New processes start from the system default.
         child_settings([]),
         %% Integer forms take the system default flags.
         child_flag(8000),
         t(fun() -> erlang:system_flag(max_heap_size, 100) end),
         t(fun() -> erlang:system_flag(max_heap_size, #{kill => true}) end),
         erlang:system_flag(max_heap_size, 0),
         erlang:system_info(max_heap_size)]
    after
        %% Restore the previous default even when an observation above
        %% fails: the changed VM-wide setting must not leak into the rest
        %% of the run.
        erlang:system_flag(max_heap_size, Old)
    end,
    Rows ++ [erlang:system_info(max_heap_size)].

%% Exit reasons: `killed` with kill => true; a kill => false process survives.
kill() ->
    [grow([{max_heap_size, #{size => 2000, error_logger => false}}]),
     grow([{max_heap_size, #{size => 2000, kill => false, error_logger => false}}]),
     grow([{max_heap_size, #{size => 0}}])].

message_queue_data() ->
    Self = self(),
    [process_flag(message_queue_data, off_heap),
     process_info(self(), message_queue_data),
     process_flag(message_queue_data, on_heap),
     process_info(self(), message_queue_data),
     t(fun() -> process_flag(message_queue_data, sideways) end),
     t(fun() -> process_flag(message_queue_data, 1) end),
     erlang:system_info(message_queue_data),
     begin
         Pid = spawn_opt(fun park/0, [{message_queue_data, off_heap}]),
         R = process_info(Pid, message_queue_data),
         Pid ! {stop, Self},
         R
     end].

%% The shape of the logged report; the sizes and stack are DREAM-specific.
report() ->
    %% Only the probe handler sees the event: the default handler's formatted
    %% text carries engine-specific sizes.
    {ok, #{level := DefaultLevel}} = logger:get_handler_config(default),
    ok = logger:set_handler_config(default, level, none),
    try
        ok = logger:add_handler(max_heap_probe, ?MODULE, #{config => self()}),
        try
            {Pid, Ref} = spawn_opt(fun() -> hold(lists:seq(1, 20000)) end,
                                   [monitor, {max_heap_size, 2000}]),
            Reason = receive {'DOWN', Ref, process, Pid, R} -> R after 5000 -> timeout end,
            Event = collect_report(Pid),
            [Reason, report_shape(Pid, Event)]
        after
            %% Runs only once the probe handler is ours: a failed
            %% registration must not retire a handler another caller owns.
            %% A failed removal surfaces instead of being swallowed.
            ok = logger:remove_handler(max_heap_probe)
        end
    after
        %% Undo whatever the happy path did not reach: a failed registration,
        %% a missing report or a crash mid-entry must not leave the muted
        %% default level behind. A failed restoration surfaces instead of
        %% being swallowed.
        ok = logger:set_handler_config(default, level, DefaultLevel)
    end.

%% The handler forwards every logger event, so select only the report this
%% worker produced. The max-heap report opens with the erl_gc.c
%% `reached_max_heap_size` format -- the process line, the `maximum heap size
%% reached` context line, and the max-heap-size line -- and carries the eight
%% documented fields with the dead worker first, so an unrelated event that
%% merely starts with the same pid, or that reuses the eight argument types
%% under its own format, cannot stand in for it. A missing report fails the
%% entry: the differential must not pass on two identical missing-report
%% results.
collect_report(Pid) ->
    receive
        {logged, Event = #{msg := {"     Process:            ~p "
                                   "~n     Context:            maximum heap size reached~n"
                                   "     Max Heap Size:      ~p~n" ++ _,
                                   [Reported, Max, Total, _Kill, _Log, _Mq,
                                    GcInfo, Stack]},
                           meta := _}}
            when Reported =:= Pid,
                 is_integer(Max), is_integer(Total),
                 is_list(GcInfo), is_list(Stack) ->
            Event
    after 5000 ->
        error(missing_max_heap_report)
    end.

report_shape(Pid, #{level := Level, msg := {Format, Args}, meta := Meta}) ->
    [Pid1, Max, Total, Kill, Log, Mq, GcInfo, Stack] = Args,
    [Level, Format, Pid1 =:= Pid, Max, is_integer(Total) andalso Total > Max,
     Kill, Log, Mq, [K || {K, V} <- GcInfo, is_integer(V)], is_list(Stack),
     lists:sort(maps:keys(Meta)), maps:get(error_logger, Meta, none)];
report_shape(_, Other) ->
    Other.

log(Event, #{config := Collector}) -> Collector ! {logged, Event}.

grow(Opts) ->
    {Pid, Ref} = spawn_opt(fun() -> hold(lists:seq(1, 20000)) end, [monitor | Opts]),
    receive {'DOWN', Ref, process, Pid, R} -> R after 5000 -> timeout end.

hold(L) -> receive after 20 -> length(L) end.

child_settings(Opts) ->
    Self = self(),
    Pid = spawn_opt(fun() -> park() end, Opts),
    Pid ! {settings, Self},
    receive {settings, Pid, S} -> S after 5000 -> timeout end.

child_flag(N) ->
    Self = self(),
    Pid = spawn(fun() -> process_flag(max_heap_size, N),
                         Self ! {flag, self(), process_info(self(), max_heap_size)} end),
    receive {flag, Pid, S} -> S after 5000 -> timeout end.

park() ->
    receive
        {settings, From} ->
            From ! {settings, self(),
                    process_info(self(), [max_heap_size, message_queue_data])};
        {stop, _} -> ok
    end.

gc_entry({garbage_collection, Items}) -> gc_entry(Items);
gc_entry(Items) -> {[K || {K, _} <- Items], lists:keyfind(max_heap_size, 1, Items)}.

t(F) -> try F() catch C:R -> {C, R} end.

%% Maps print as sorted pair lists: key order is not the property under test.
run(Entry) -> norm(?MODULE:Entry()).

norm(M) when is_map(M) -> {map, lists:sort([{norm(K), norm(V)} || {K, V} <- maps:to_list(M)])};
norm(L) when is_list(L) -> [norm(E) || E <- L];
norm(T) when is_tuple(T) -> list_to_tuple(norm(tuple_to_list(T)));
norm(X) -> X.
