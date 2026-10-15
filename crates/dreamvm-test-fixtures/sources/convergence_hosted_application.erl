%% One application owns the supervisor, original service and its crash reports.
%% Stock OTP uses the BEAM worker; DREAM installs the compiled Rust factory.
%% proc_lib:init_p/5, get_ancestors/0 and crash_report/4 in pinned OTP own the
%% startup and structured-report contracts observed here.
-module(convergence_hosted_application).
-behaviour(application).
-behaviour(gen_server).
-export([start/2, stop/1, init/1, start_worker/0, run/0, probe/0,
         handle_call/3, handle_cast/2, handle_info/2, terminate/2,
         log/2, adding_handler/1, removing_handler/1]).

start(_, _) -> supervisor:start_link({local, hosted_policy_supervisor}, ?MODULE, supervisor).
stop(_) -> ok.
init(supervisor) ->
    {ok, {{one_for_one, 3, 10},
          [{policy, {?MODULE, start_worker, []}, permanent, 5000, worker, [?MODULE]}]}};
init(worker) -> {ok, []}.

start_worker() ->
    try dreamvm:spawn_native(hosted_report_policy, [], hosted_report_policy)
    catch error:undef -> gen_server:start_link({local, hosted_report_policy}, ?MODULE, worker, [])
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
handle_call(crash, _, _) -> convergence_mixed_target:nested_error_inner().
handle_cast(_, State) -> {noreply, State}.
handle_info(_, State) -> {noreply, State}.
terminate(_, _) -> ok.
adding_handler(Config) -> {ok, Config}.
removing_handler(_) -> ok.
log(Event, #{config := #{observer := Observer}}) -> Observer ! {hosted_report, Event}, ok.

run() ->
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
    _ = try gen_server:call(Old, crash) of
            Reply -> error({unexpected_crash_reply, Reply})
        catch exit:CallReason -> CallReason end,
    Reason = receive {'DOWN', Monitor, process, Old, DownReason} -> DownReason
             after 5000 -> error(missing_original_down) end,
    {nested_error, Stacktrace = [_ | _]} = Reason,
    [{convergence_mixed_target, nested_error_inner, _, _} | _] = Stacktrace,
    Report = await_report(Old, GL, Ancestors, Initial, Stacktrace, [],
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
valid_initial(_) -> false.

await_report(Pid, GL, Ancestors, Initial, Stacktrace, Seen, Deadline) ->
    Remaining = max(0, Deadline - erlang:monotonic_time(millisecond)),
    receive
        {hosted_report, #{meta := #{pid := Pid, gl := GL},
                          msg := {report, #{label := {proc_lib, crash},
                                            report := [Info, _]}}}} ->
            {pid, Pid} = lists:keyfind(pid, 1, Info),
            {ancestors, Ancestors} = lists:keyfind(ancestors, 1, Info),
            {M, F, Arity} = Initial,
            {initial_call, {M, F, DummyArguments}} = lists:keyfind(initial_call, 1, Info),
            Arity = length(DummyArguments),
            {error_info, {error, nested_error, Stacktrace}} = lists:keyfind(error_info, 1, Info),
            true;
        {hosted_report, #{meta := #{pid := Pid}, msg := Message}} ->
            await_report(Pid, GL, Ancestors, Initial, Stacktrace, [report_label(Message) | Seen], Deadline);
        {hosted_report, #{msg := Message}} ->
            await_report(Pid, GL, Ancestors, Initial, Stacktrace,
                         [{other_process, report_label(Message)} | Seen], Deadline)
    after Remaining -> {missing_structured_report, lists:reverse(Seen)}
    end.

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
