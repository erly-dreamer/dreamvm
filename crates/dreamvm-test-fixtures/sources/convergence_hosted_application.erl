%% One application owns the supervisor, original service and its crash reports.
%% Stock OTP uses the BEAM worker; DREAM installs the compiled Rust factory.
%% proc_lib:init_p/5, get_ancestors/0 and crash_report/4 in pinned OTP own the
%% startup and structured-report contracts observed here.
-module(convergence_hosted_application).
-behaviour(application).
-behaviour(gen_server).
-export([start/2, stop/1, init/1, start_worker/0, run/0, probe/0,
         handle_call/3, handle_cast/2, handle_info/2, terminate/2,
         run_throw/0, throw_outer/0, nested_throw_bridge/0, throw_inner/0,
         run_forced_signal/0, signal_outer/0, nested_signal_bridge/0, signal_wait/0,
         init_uncaught_worker/0,
         run_neighbours/0, run_cross_home_neighbours/0,
         run_foreign_neighbours/1, run_disconnected_foreign_neighbours/1,
         crash_with_foreign_neighbour/0,
         await_neighbour_wait/1,
         crash_with_neighbour/0, crash_with_cross_home_neighbour/0, neighbour_wait/1,
         run_neighbour_bound/0, crash_with_neighbour_chain/0, chain_neighbour_wait/2,
         run_neighbour_metadata/0, crash_with_neighbour_metadata/0,
         run_exit_reports/0, abnormal_exit/0, normal_exit/0, shutdown_exit/0,
         shutdown_tuple_exit/0, nested_exit_bridge/0, exit_inner/0,
         log/2, adding_handler/1, removing_handler/1]).

start(_, _) -> supervisor:start_link({local, hosted_policy_supervisor}, ?MODULE, supervisor).
stop(_) -> ok.
init(supervisor) ->
    {ok, {{one_for_one, 3, 10},
          [{policy, {?MODULE, start_worker, []}, permanent, 5000, worker, [?MODULE]}]}};
init(worker) -> {ok, []}.

start_worker() ->
    try dreamvm:spawn_native(hosted_report_policy, [], hosted_report_policy)
    catch error:undef ->
        case application:get_env(?MODULE, uncaught_entry, false) of
            true -> proc_lib:start_link(?MODULE, init_uncaught_worker, []);
            false -> gen_server:start_link({local, hosted_report_policy}, ?MODULE, worker, [])
        end
    end.

%% An uncaught native Apply action propagates a child exception to the process
%% root. gen_server instead catches lexical callback throws as return values.
%% This stock worker retains proc_lib startup/report ownership and the same
%% supervisor and gen-call protocol while letting this exception escape.
init_uncaught_worker() ->
    true = register(hosted_report_policy, self()),
    proc_lib:init_ack({ok, self()}),
    uncaught_worker_loop().

uncaught_worker_loop() ->
    receive
        {'$gen_call', From, probe} ->
            gen_server:reply(From, probe()),
            uncaught_worker_loop();
        {'$gen_call', _, uncaught_throw} -> throw_inner()
    end.

probe() ->
    Before = snapshot(),
    {Pid, {Pid, undefined}, after_inner, {outer_root, Live}} =
        convergence_mixed_target:nested_outer(),
    true = Live =:= lists:seq(1, 256),
    Before = snapshot(),
    {Pid, Before}.

snapshot() ->
    {self(), group_leader(), get('$ancestors'), get('$initial_call')}.

handle_call(probe, _, State) -> {reply, probe(), State};
handle_call(crash, _, _) -> convergence_mixed_target:nested_error_inner();
handle_call(crash_neighbours, _, _) -> crash_with_neighbour();
handle_call(Request, _, _) when Request =:= crash_foreign_neighbours;
                                Request =:= crash_hidden_foreign_neighbours;
                                Request =:= crash_disconnected_foreign_neighbours -> crash_with_foreign_neighbour();
handle_call(crash_cross_home_neighbours, _, _) -> crash_with_cross_home_neighbour();
handle_call(crash_neighbour_chain, _, _) -> crash_with_neighbour_chain();
handle_call(crash_neighbour_metadata, _, _) -> crash_with_neighbour_metadata();
handle_call(uncaught_throw, _, _) -> throw_inner();
handle_call(forced_signal, _, _) -> signal_wait();
handle_call(abnormal_exit, _, _) -> abnormal_exit();
handle_call(normal_exit, _, _) -> normal_exit();
handle_call(shutdown_exit, _, _) -> shutdown_exit();
handle_call(shutdown_tuple_exit, _, _) -> shutdown_tuple_exit().
handle_cast(_, State) -> {noreply, State}.
handle_info(_, State) -> {noreply, State}.
terminate(_, _) -> ok.
adding_handler(Config) -> {ok, Config}.
removing_handler(_) -> ok.
log(Event, #{config := #{observer := Observer}}) -> Observer ! {hosted_report, Event}, ok.

run() ->
    run_failure(crash, error, nested_error, convergence_mixed_target, nested_error_inner).

run_throw() ->
    run_failure(uncaught_throw, throw, hosted_throw, ?MODULE, throw_inner).

run_neighbours() ->
    run_neighbours(crash_neighbours).

run_cross_home_neighbours() ->
    run_neighbours(crash_cross_home_neighbours).

run_disconnected_foreign_neighbours(Peer) ->
    ok = application:set_env(convergence_hosted_application, foreign_report_mode, disconnected),
    try run_foreign_neighbours(Peer)
    after application:unset_env(convergence_hosted_application, foreign_report_mode) end.

run_foreign_neighbours(Peer) ->
    pong = net_adm:ping(Peer),
    Visible = lists:member(Peer, nodes()),
    true = Visible orelse lists:member(Peer, nodes(hidden)),
    {module, rpc} = code:ensure_loaded(rpc),
    %% The real call/4 wrapper calls call/5 under the same dying PID.
    1 = erlang:trace_pattern({rpc, call, 5}, true, [local]),
    Original = whereis(hosted_report_policy),
    1 = erlang:trace(Original, true, [call, {tracer, self()}]),
    try
        ok = application:set_env(convergence_hosted_application, neighbour_node, Peer),
        Disconnected = application:get_env(convergence_hosted_application, foreign_report_mode, connected) =:= disconnected,
        Request = case {Disconnected, Visible} of
            {true, _} -> crash_disconnected_foreign_neighbours;
            {false, true} -> crash_foreign_neighbours;
            {false, false} -> crash_hidden_foreign_neighbours
        end,
        {true, true, true} = run_neighbours(Request),
        Delivered = erlang:trace_delivered(Original),
        receive {trace_delivered, Original, Delivered} -> ok
        after 5000 -> error(foreign_report_trace_not_delivered) end,
        Calls = foreign_report_calls(Original, Peer, 0),
        true = case Visible andalso not Disconnected of true -> Calls > 0; false -> Calls =:= 0 end,
        {true, true, true, true}
    after
        erlang:trace_pattern({rpc, call, 5}, false, [local])
    end.

foreign_report_calls(Original, Peer, Count) ->
    receive
        %% Setup cannot satisfy the dying caller report-query witness.
        {trace, Original, call,
         {rpc, call, [Peer, ?MODULE, await_neighbour_wait, [Target], infinity]}}
          when node(Target) =:= Peer ->
            foreign_report_calls(Original, Peer, Count);
        {trace, Original, call,
         {rpc, call, [Peer, erlang, process_info, [Target, _Item], infinity]}}
          when node(Target) =:= Peer ->
            foreign_report_calls(Original, Peer, Count + 1);
        {trace, Original, call, Other} -> error({unexpected_report_rpc, Other})
    after 0 -> Count
    end.

crash_with_foreign_neighbour() ->
    {ok, Peer} = application:get_env(convergence_hosted_application, neighbour_node),
    Neighbour = spawn_link(Peer, ?MODULE, neighbour_wait, [self()]),
    receive {neighbour_ready, Neighbour, _} -> ok
    after 5000 -> error(foreign_neighbour_not_ready) end,
    ok = rpc:call(Peer, ?MODULE, await_neighbour_wait, [Neighbour]),
    case application:get_env(convergence_hosted_application, foreign_report_mode, connected) of
        disconnected ->
            _ = process_flag(trap_exit, true),
            true = disconnect_node(Peer),
            receive {'EXIT', Neighbour, noconnection} -> ok
            after 5000 -> error(foreign_disconnect_not_folded) end,
            false = lists:member(Peer, nodes(connected));
        connected -> ok
    end,
    convergence_mixed_target:nested_error_inner().

await_neighbour_wait(Neighbour) ->
    await_signal_wait(Neighbour, erlang:monotonic_time(millisecond) + 5000).

run_neighbour_bound() ->
    run_neighbours(crash_neighbour_chain).

run_neighbour_metadata() ->
    run_neighbours(crash_neighbour_metadata).

run_neighbours(Request) ->
    true = register(hosted_neighbour_observer, self()),
    Result = run_failure(Request, error, nested_error,
                         convergence_mixed_target, nested_error_inner),
    true = unregister(hosted_neighbour_observer),
    Result.

crash_with_neighbour() ->
    Parent = self(),
    Neighbour = spawn_link(?MODULE, neighbour_wait, [Parent]),
    crash_after_neighbour_ready(Neighbour, any).

crash_with_neighbour_metadata() ->
    Metadata = {<<"opaque_module">>, {opaque, function}, 2},
    Neighbour = spawn_link(?MODULE, neighbour_wait, [{self(), Metadata}]),
    crash_after_neighbour_ready(Neighbour, any).

crash_with_cross_home_neighbour() ->
    Home = erlang:system_info(scheduler_id),
    _ = process_flag(scheduler, Home),
    OtherHome = 3 - Home,
    Neighbour = spawn_opt(?MODULE, neighbour_wait, [self()], [link, {scheduler, OtherHome}]),
    crash_after_neighbour_ready(Neighbour, OtherHome).

crash_after_neighbour_ready(Neighbour, ExpectedHome) ->
    receive {neighbour_ready, Neighbour, ActualHome} ->
        true = ExpectedHome =:= any orelse ActualHome =:= ExpectedHome
    after 5000 -> error(neighbour_not_ready)
    end,
    ok = await_signal_wait(Neighbour, erlang:monotonic_time(millisecond) + 5000),
    convergence_mixed_target:nested_error_inner().

neighbour_wait(Argument) ->
    {Parent, Initial} = case Argument of
        Pid when is_pid(Pid) -> {Pid, {?MODULE, neighbour_wait, 1}};
        {Pid, Metadata} -> {Pid, Metadata}
    end,
    put('$initial_call', Initial),
    put('$ancestors', [Parent]),
    put('$process_label', hosted_crash_neighbour),
    {hosted_neighbour_observer, node(Parent)} ! {hosted_neighbour, self()},
    Parent ! {neighbour_ready, self(), erlang:system_info(scheduler_id)},
    receive unexpected_neighbour_resume -> error(neighbour_resumed) end.

%% A chain makes both the visited bound and reverse report order independent
%% of unspecified sibling link ordering. The final linked worker is real but
%% lies outside proc_lib's neighbour bound.
crash_with_neighbour_chain() ->
    First = spawn_link(?MODULE, chain_neighbour_wait, [self(), 1]),
    receive {chain_ready, First, Chain} ->
        hosted_neighbour_observer ! {hosted_neighbour_chain, Chain}
    after 5000 -> error(neighbour_chain_not_ready)
    end,
    ok = await_signal_wait(First, erlang:monotonic_time(millisecond) + 5000),
    convergence_mixed_target:nested_error_inner().

chain_neighbour_wait(Parent, Depth) ->
    put('$ancestors', [Parent]),
    put('$initial_call', {?MODULE, chain_neighbour_wait, 2}),
    put('$process_label', Depth),
    Tail = case Depth of
        16 -> [];
        _ ->
            Child = spawn_link(?MODULE, chain_neighbour_wait, [self(), Depth + 1]),
            receive {chain_ready, Child, Rest} ->
                ok = await_signal_wait(Child, erlang:monotonic_time(millisecond) + 5000),
                Rest
            after 5000 -> error(neighbour_chain_child_not_ready)
            end
    end,
    Parent ! {chain_ready, self(), [{self(), Depth} | Tail]},
    receive unexpected_neighbour_resume -> error(neighbour_chain_resumed) end.

throw_outer() -> ?MODULE:nested_throw_bridge().
nested_throw_bridge() -> throw_inner().
throw_inner() -> throw(hosted_throw).

signal_outer() -> ?MODULE:nested_signal_bridge().
nested_signal_bridge() -> signal_wait().
signal_wait() ->
    hosted_signal_controller ! {hosted_signal_waiting, self()},
    receive hosted_signal_release -> error(unexpected_signal_resume) end.

%% kill is an untrappable signal, not an exit/1 exception caught by proc_lib.
%% Its native counterpart parks a real Rust continuation beneath this receive.
run_forced_signal() ->
    true = register(hosted_signal_controller, self()),
    ok = logger:add_handler(hosted_report_probe, ?MODULE, #{config => #{observer => self()}}),
    ok = logger:error(#{label => {?MODULE, handler_ready}}),
    receive
        {hosted_report, #{msg := {report, #{label := {?MODULE, handler_ready}}}}} -> ok
    after 5000 -> error(logger_handler_not_ready)
    end,
    Old = whereis(hosted_report_policy),
    {Old, {Old, GL, Ancestors, Initial}} = gen_server:call(Old, probe),
    {ok, convergence_hosted_application} = application:get_application(Old),
    true = valid_initial(Initial),
    Monitor = monitor(process, Old),
    Controller = self(),
    {Requester, RequestMonitor} = spawn_monitor(fun() ->
        Result = catch gen_server:call(Old, forced_signal),
        Controller ! {hosted_signal_call, self(), Result}
    end),
    receive {hosted_signal_waiting, Old} -> ok
    after 5000 -> error(missing_original_nested_receive)
    end,
    ok = await_signal_wait(Old, erlang:monotonic_time(millisecond) + 5000),
    true = exit(Old, kill),
    receive {'DOWN', Monitor, process, Old, killed} -> ok
    after 5000 -> error(missing_original_killed_down)
    end,
    receive
        {hosted_signal_call, Requester, {'EXIT', {killed, {gen_server, call, [Old, forced_signal]}}}} -> ok
    after 5000 -> error(missing_original_killed_call)
    end,
    receive {'DOWN', RequestMonitor, process, Requester, normal} -> ok
    after 5000 -> error(missing_requester_retirement)
    end,
    New = await_replacement(Old, erlang:monotonic_time(millisecond) + 5000),
    {New, {New, GL, Ancestors, Initial}} = gen_server:call(New, probe),
    _ = sys:get_state(logger_proxy),
    Silent = receive {hosted_report, #{meta := #{pid := Old}}} -> false
             after 0 -> true end,
    ok = logger:remove_handler(hosted_report_probe),
    ok = application:stop(convergence_hosted_application),
    false = is_process_alive(New),
    true = unregister(hosted_signal_controller),
    {true, Silent, true}.

await_signal_wait(Pid, Deadline) ->
    case process_info(Pid, status) of
        {status, waiting} -> ok;
        _ ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> await_signal_wait(Pid, Deadline) end
    end.

run_failure(Request, Class, RawReason, InnerModule, InnerFunction) ->
    ok = logger:add_handler(hosted_report_probe, ?MODULE, #{config => #{observer => self()}}),
    ok = logger:error(#{label => {?MODULE, handler_ready}}),
    receive
        {hosted_report, #{msg := {report, #{label := {?MODULE, handler_ready}}}}} -> ok
    after 5000 -> error(logger_handler_not_ready)
    end,
    Supervisor = whereis(hosted_policy_supervisor),
    Old = whereis(hosted_report_policy),
    {Old, {Old, GL, Ancestors, Initial}} = gen_server:call(Old, probe),
    {ok, convergence_hosted_application} = application:get_application(Old),
    [hosted_policy_supervisor | _] = Ancestors,
    true = valid_initial(Initial),
    Monitor = monitor(process, Old),
    _ = try gen_server:call(Old, Request) of
            Reply -> error({unexpected_crash_reply, Reply})
        catch exit:CallReason -> CallReason end,
    Reason = receive {'DOWN', Monitor, process, Old, DownReason} -> DownReason
             after 5000 -> error(missing_original_down) end,
    {ExitReason, Stacktrace = [_ | _]} = Reason,
    ExitReason = case Class of error -> RawReason; throw -> {nocatch, RawReason} end,
    [{InnerModule, InnerFunction, _, _} | _] = Stacktrace,
    Neighbour = case Request of
        Omitted when Omitted =:= crash_hidden_foreign_neighbours;
                     Omitted =:= crash_disconnected_foreign_neighbours ->
            receive {hosted_neighbour, N} -> {omitted, N}
            after 5000 -> error(missing_hidden_neighbour_identity)
            end;
        crash_neighbour_metadata ->
            receive {hosted_neighbour, N} -> {metadata, N}
            after 5000 -> error(missing_neighbour_identity)
            end;
        crash_neighbour_chain ->
            receive {hosted_neighbour_chain, Chain} -> {chain, Chain}
            after 5000 -> error(missing_neighbour_chain)
            end;
        Request when Request =:= crash_neighbours;
                     Request =:= crash_cross_home_neighbours;
                     Request =:= crash_foreign_neighbours ->
            receive {hosted_neighbour, N} -> N
            after 5000 -> error(missing_neighbour_identity)
            end;
        _ -> undefined
    end,
    Report = await_report(Old, GL, Ancestors, Initial, Class, RawReason, Stacktrace, Neighbour, [],
                          erlang:monotonic_time(millisecond) + 5000),
    New = await_replacement(Old, erlang:monotonic_time(millisecond) + 5000),
    {New, {New, GL, Ancestors, Initial}} = gen_server:call(New, probe),
    ok = logger:remove_handler(hosted_report_probe),
    ok = application:stop(convergence_hosted_application),
    undefined = whereis(hosted_report_policy),
    undefined = whereis(hosted_policy_supervisor),
    false = is_process_alive(New),
    false = is_process_alive(Supervisor),
    {true, Report, true}.

valid_initial({dreamvm_native, gen_server, 0}) -> true;
valid_initial({?MODULE, init, 1}) -> true;
valid_initial({?MODULE, init_uncaught_worker, 0}) -> true;
valid_initial(_) -> false.

await_report(Pid, GL, Ancestors, Initial, Class, Reason, Stacktrace, Neighbour, Seen, Deadline) ->
    Remaining = max(0, Deadline - erlang:monotonic_time(millisecond)),
    receive
        {hosted_report, #{meta := #{pid := Pid, gl := GL},
                          msg := {report, #{label := {proc_lib, crash},
                                            report := [Info, Neighbours]}}}} ->
            {pid, Pid} = lists:keyfind(pid, 1, Info),
            {ancestors, Ancestors} = lists:keyfind(ancestors, 1, Info),
            {M, F, Arity} = Initial,
            {initial_call, {M, F, DummyArguments}} = lists:keyfind(initial_call, 1, Info),
            Arity = length(DummyArguments),
            {error_info, {Class, Reason, Stacktrace}} = lists:keyfind(error_info, 1, Info),
            true = valid_neighbours(Neighbour, Pid, Neighbours),
            true;
        {hosted_report, #{meta := #{pid := Pid}, msg := Message}} ->
            await_report(Pid, GL, Ancestors, Initial, Class, Reason, Stacktrace, Neighbour, [report_label(Message) | Seen], Deadline);
        {hosted_report, #{msg := Message}} ->
            await_report(Pid, GL, Ancestors, Initial, Class, Reason, Stacktrace, Neighbour,
                         [{other_process, report_label(Message)} | Seen], Deadline)
    after Remaining -> {missing_structured_report, lists:reverse(Seen)}
    end.

valid_neighbours(undefined, _, _) -> true;
valid_neighbours({omitted, Neighbour}, _, []) when is_pid(Neighbour) -> true;
valid_neighbours({metadata, Neighbour}, Parent, Reports) ->
    valid_neighbour(Neighbour, Parent, Reports,
                    {<<"opaque_module">>, {opaque, function}, ['Argument__1', 'Argument__2']});
valid_neighbours({chain, Chain}, _, Reports) ->
    16 = length(Chain),
    Expected = lists:reverse(lists:sublist(Chain, 15)),
    Actual = lists:map(fun({neighbour, Info}) ->
        {pid, Pid} = lists:keyfind(pid, 1, Info),
        {process_label, Depth} = lists:keyfind(process_label, 1, Info),
        {Pid, Depth}
    end, Reports),
    Expected =:= Actual;
valid_neighbours(Neighbour, Parent, Reports) when is_pid(Neighbour) ->
    valid_neighbour(Neighbour, Parent, Reports, {?MODULE, neighbour_wait, ['Argument__1']});
valid_neighbours(_, _, _) -> false.

valid_neighbour(Neighbour, Parent, [{neighbour, Info}], Initial) ->
    {pid, Neighbour} = lists:keyfind(pid, 1, Info),
    {registered_name, []} = lists:keyfind(registered_name, 1, Info),
    {process_label, hosted_crash_neighbour} = lists:keyfind(process_label, 1, Info),
    {initial_call, Initial} = lists:keyfind(initial_call, 1, Info),
    {current_function, {?MODULE, neighbour_wait, 1}} = lists:keyfind(current_function, 1, Info),
    {ancestors, [Parent]} = lists:keyfind(ancestors, 1, Info),
    {message_queue_len, 0} = lists:keyfind(message_queue_len, 1, Info),
    {links, [Parent]} = lists:keyfind(links, 1, Info),
    {trap_exit, false} = lists:keyfind(trap_exit, 1, Info),
    {status, waiting} = lists:keyfind(status, 1, Info),
    lists:foreach(fun(Key) ->
        {Key, Value} = lists:keyfind(Key, 1, Info),
        true = is_integer(Value) andalso Value >= 0
    end, [heap_size, stack_size, reductions]),
    {current_stacktrace, [{?MODULE, neighbour_wait, 1, _} | _]} =
        lists:keyfind(current_stacktrace, 1, Info),
    true;
valid_neighbour(_, _, _, _) -> false.

report_label({report, #{label := Label}}) -> Label;
report_label({_, _}) -> formatted;
report_label(_) -> other.

await_replacement(Old, Deadline) ->
    case whereis(hosted_report_policy) of
        New when is_pid(New), New =/= Old -> New;
        _ ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> await_replacement(Old, Deadline) end
    end.

%% These are actual exit/1 exceptions, not externally delivered kill signals.
%% The linked Rust callback catches and re-raises the child's original stack.
abnormal_exit() -> nested_exit_outer(hosted_exit).
normal_exit() -> nested_exit_outer(normal).
shutdown_exit() -> nested_exit_outer(shutdown).
shutdown_tuple_exit() -> nested_exit_outer({shutdown, hosted_detail}).
nested_exit_outer(Reason) ->
    put(hosted_exit_reason, Reason),
    nested_exit_bridge().
nested_exit_bridge() -> exit_inner().
exit_inner() -> exit(get(hosted_exit_reason)).

run_exit_reports() ->
    ok = logger:add_handler(hosted_report_probe, ?MODULE, #{config => #{observer => self()}}),
    ok = logger:error(#{label => {?MODULE, handler_ready}}),
    receive
        {hosted_report, #{msg := {report, #{label := {?MODULE, handler_ready}}}}} -> ok
    after 5000 -> error(logger_handler_not_ready)
    end,
    Abnormal = exit_case(abnormal_exit, hosted_exit, report),
    %% Preserve the original supervisor restart budget. The exclusions run in
    %% a fresh real application, with no longer timeout or relaxed intensity.
    ok = application:stop(convergence_hosted_application),
    {ok, _} = application:ensure_all_started(convergence_hosted_application),
    Normal = exit_case(normal_exit, normal, silent),
    Shutdown = exit_case(shutdown_exit, shutdown, silent),
    ShutdownTuple = exit_case(shutdown_tuple_exit, {shutdown, hosted_detail}, silent),
    ok = logger:remove_handler(hosted_report_probe),
    ok = application:stop(convergence_hosted_application),
    {Abnormal, Normal, Shutdown, ShutdownTuple}.

exit_case(Request, Reason, Reporting) ->
    Old = whereis(hosted_report_policy),
    {Old, {Old, GL, Ancestors, Initial}} = gen_server:call(Old, probe),
    {ok, convergence_hosted_application} = application:get_application(Old),
    true = valid_initial(Initial),
    Monitor = monitor(process, Old),
    _ = try gen_server:call(Old, Request) of
            Reply -> error({unexpected_exit_reply, Reply})
        catch exit:CallReason -> CallReason end,
    receive {'DOWN', Monitor, process, Old, Reason} -> ok
    after 5000 -> error(missing_original_exit_down)
    end,
    New = await_replacement(Old, erlang:monotonic_time(millisecond) + 5000),
    {New, {New, GL, Ancestors, Initial}} = gen_server:call(New, probe),
    case Reporting of
        report -> await_exit_report(Old, GL, Ancestors, Initial, Reason, [],
                                    erlang:monotonic_time(millisecond) + 5000);
        silent ->
            %% On DREAM this consumer uses one owning scheduler: its original
            %% post-close publication precedes replacement execution. OTP's
            %% proc_lib publishes before DOWN. The real logger proxy processes
            %% its earlier event before this system-message acknowledgement.
            _ = sys:get_state(logger_proxy),
            receive {hosted_report, #{meta := #{pid := Old}}} -> false
            after 0 -> true
            end
    end.

await_exit_report(Pid, GL, Ancestors, Initial, Reason, Seen, Deadline) ->
    Remaining = max(0, Deadline - erlang:monotonic_time(millisecond)),
    receive
        {hosted_report, #{meta := #{pid := Pid, gl := GL},
                          msg := {report, #{label := {proc_lib, crash},
                                            report := [Info, _]}}}} ->
            {pid, Pid} = lists:keyfind(pid, 1, Info),
            {ancestors, Ancestors} = lists:keyfind(ancestors, 1, Info),
            {M, F, Arity} = Initial,
            {initial_call, {M, F, Arguments}} = lists:keyfind(initial_call, 1, Info),
            Arity = length(Arguments),
            {error_info, {exit, Reason, Stacktrace = [_ | _]}} =
                lists:keyfind(error_info, 1, Info),
            [{?MODULE, exit_inner, _, _} | _] = Stacktrace,
            true;
        {hosted_report, #{meta := #{pid := Pid}, msg := Message}} ->
            await_exit_report(Pid, GL, Ancestors, Initial, Reason,
                              [report_label(Message) | Seen], Deadline);
        {hosted_report, #{msg := Message}} ->
            await_exit_report(Pid, GL, Ancestors, Initial, Reason,
                              [{other_process, report_label(Message)} | Seen], Deadline)
    after Remaining -> {missing_exit_report, lists:reverse(Seen)}
    end.
