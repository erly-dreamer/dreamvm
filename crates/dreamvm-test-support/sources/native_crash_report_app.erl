%% An OTP application whose supervisor starts a Rust service, and the checks
%% on the crash reports the service's exits produce.
%%
%% On DREAM `dreamvm_native:spawn_link/3` starts the test's Rust policy; on stock
%% OTP, where no `dreamvm` module exists, this module's gen_server stands in.
%% The report is proc_lib:crash_report/4 in pinned OTP: `[Info, Neighbours]`
%% under the label `{proc_lib, crash}`, logged by the dying process, so its
%% handler runs before the process's 'DOWN' is sent. Each crash-report check
%% row passes with the value `true`; the aggregate `checks/1` returns `ok`
%% when every row passed, otherwise the list of `{failed, Check, Observed}`
%% rows.
-module(native_crash_report_app).
-behaviour(application).
-behaviour(supervisor).
-export([start/2, stop/1, init/1, start_policy/0]).
-export([handle_call/3, handle_cast/2]).
-export([identity/0, self_view/1, spawn_neighbour/0, neighbour_wait/1, wait/0]).
-export([foreign_view/0, terminate_report/0]).
-export([crash_report/0, neighbour_report/0, quiet_exits/0, killed_quietly/0]).
-export([adding_handler/1, removing_handler/1, log/2]).

start(_, _) -> supervisor:start_link({local, native_crash_sup}, ?MODULE, supervisor).
stop(_) -> ok.

init(supervisor) ->
    {ok, {#{strategy => one_for_one, intensity => 10, period => 10},
          [#{id => policy, start => {?MODULE, start_policy, []}}]}};
init(policy) -> {ok, []}.

start_policy() ->
    try dreamvm_native:spawn_link(crash_report_policy, [], crash_report_policy)
    catch error:undef ->
        gen_server:start_link({local, crash_report_policy}, ?MODULE, policy, [])
    end.

%% The stock OTP policy's gen_server callbacks: the requests the Rust policy
%% answers.
handle_call(identity, _, State) -> {reply, identity(), State};
handle_call({self_view, Items}, _, State) -> {reply, self_view(Items), State};
handle_call(neighbour, _, State) -> {reply, spawn_neighbour(), State};
handle_call(wait, _, State) -> {reply, wait(), State};
handle_call({stop, Reason}, _, State) -> {stop, Reason, State}.
handle_cast(_, State) -> {noreply, State}.

%% Run as the policy process.
identity() -> {self(), group_leader(), get('$ancestors'), get('$initial_call')}.

%% Run as the policy process: what it sees of itself.
self_view(Items) -> process_info(self(), Items).

%% Run as the policy process: a linked neighbour that does not trap exits,
%% waiting in a receive.
spawn_neighbour() ->
    Neighbour = spawn_link(?MODULE, neighbour_wait, [self()]),
    %% 1s keeps the readiness bound well under the caller's default 5s
    %% gen_server:call budget (bound + status poll below together stay < 2s).
    receive {neighbour_ready, Neighbour} -> ok
    after 1000 -> erlang:error({neighbour_not_ready, Neighbour})
    end,
    ok = await_status(Neighbour, waiting, 500),
    Neighbour.

%% Run as the policy process: tells the checker it waits, then never returns.
wait() ->
    native_crash_checker ! {policy_waiting, self()},
    receive never -> ok end.

neighbour_wait(Policy) ->
    put('$ancestors', [Policy]),
    put('$initial_call', {?MODULE, neighbour_wait, 1}),
    Policy ! {neighbour_ready, self()},
    receive never -> ok end.

%% The policy starts with its supervisor's group leader, an abnormal exit is
%% reported with its startup identity, and the supervisor's replacement starts
%% with the same identity.
crash_report() ->
    with_handler(fun() ->
        {Policy, GL, Ancestors, Initial} = Identity = identity_of(crash_report_policy),
        Reason = {policy_crashed, self()},
        stop_policy(Policy, Reason),
        Report = take_report(Policy),
        {Replacement, GL2, Ancestors2, Initial2} = identity_of(replacement(Policy)),
        checks([{group_leader,
                 process_info(whereis(native_crash_sup), group_leader) =:= {group_leader, GL}},
                {replacement_is_new, Replacement =/= Policy},
                {replacement_identity, {GL2, Ancestors2, Initial2} =:= {GL, Ancestors, Initial}},
                {supervisor_first_ancestor, hd(Ancestors) =:= native_crash_sup}
                | report_checks(Report, Identity, Reason)])
    end).

%% The report names the linked neighbour that waits in a receive.
neighbour_report() ->
    with_handler(fun() ->
        {Policy, _, _, _} = Identity = identity_of(crash_report_policy),
        Neighbour = gen_server:call(Policy, neighbour),
        Reason = {policy_crashed, neighbour},
        stop_policy(Policy, Reason),
        Report = take_report(Policy),
        _ = replacement(Policy),
        Neighbours = case Report of
            {report, #{report := [_, N]}, _} -> N;
            _ -> missing
        end,
        checks(report_checks(Report, Identity, Reason)
               ++ neighbour_checks(Neighbours, Neighbour, Policy))
    end).

%% Another process's process_info of the policy is what the policy sees of
%% itself: its links (its supervisor and a neighbour), dictionary, group
%% leader (its application master) and trap_exit. Its monitored_by holds this
%% checker's monitor, and the group leader names the application.
foreign_view() ->
    {Policy, _, _, _} = identity_of(crash_report_policy),
    Neighbour = gen_server:call(Policy, neighbour),
    Monitor = monitor(process, Policy),
    Items = [links, dictionary, group_leader, trap_exit],
    Own = gen_server:call(Policy, {self_view, Items}),
    Foreign = process_info(Policy, Items),
    {monitored_by, MonitoredBy} = process_info(Policy, monitored_by),
    true = demonitor(Monitor, [flush]),
    {links, Links} = lists:keyfind(links, 1, Foreign),
    checks([{agrees, Foreign =:= Own},
            {links_neighbour, lists:member(Neighbour, Links)},
            {links_supervisor, lists:member(whereis(native_crash_sup), Links)},
            {monitored_by_checker, lists:member(self(), MonitoredBy)},
            {application, application:get_application(Policy) =:= {ok, ?MODULE}}]).

%% A policy that stops with a reason logs gen_server's {gen_server, terminate}
%% report, naming the request it handled and its caller, before proc_lib's
%% crash report.
terminate_report() ->
    with_handler(fun() ->
        {Policy, _, _, _} = identity_of(crash_report_policy),
        Reason = {policy_crashed, terminate_report},
        stop_policy(Policy, Reason),
        Reports = take_reports(Policy),
        _ = replacement(Policy),
        Labels = [maps:get(label, R) || R <- Reports],
        Terminate = case Reports of
            [#{label := {gen_server, terminate}} = T | _] -> T;
            _ -> #{}
        end,
        Self = self(),
        checks([{order, Labels =:= [{gen_server, terminate}, {proc_lib, crash}]},
                {name, maps:get(name, Terminate, missing) =:= crash_report_policy},
                {last_message, maps:get(last_message, Terminate, missing) =:= {stop, Reason}},
                {reason, maps:get(reason, Terminate, missing) =:= Reason},
                {log, maps:get(log, Terminate, missing) =:= []},
                {state, maps:is_key(state, Terminate)},
                {client_info, case maps:get(client_info, Terminate, missing) of
                                  {Self, {Self, Stack}} -> is_list(Stack);
                                  Other -> Other
                              end},
                {process_label, maps:get(process_label, Terminate, missing) =:= undefined}])
    end).

%% Every report logged for `Policy`, in order.
take_reports(Policy) ->
    receive
        {native_crash_report, #{msg := {report, Report}, meta := #{pid := Policy}}} ->
            [Report | take_reports(Policy)]
    after 0 -> []
    end.

%% proc_lib reports no exit with reason normal, shutdown or {shutdown, _}.
quiet_exits() ->
    with_handler(fun() ->
        checks([{Reason, quiet_exit(Reason)}
                || Reason <- [normal, shutdown, {shutdown, detail}]])
    end).

%% A policy killed while it waits in BEAM code it called is not reported:
%% `kill` is a signal, not an exception proc_lib catches.
killed_quietly() ->
    with_handler(fun() ->
        true = register(native_crash_checker, self()),
        {Policy, _, _, _} = identity_of(crash_report_policy),
        Monitor = monitor(process, Policy),
        spawn(fun() -> gen_server:call(Policy, wait, infinity) end),
        receive {policy_waiting, Policy} -> ok
        after 5000 -> exit(policy_not_waiting)
        end,
        true = exit(Policy, kill),
        receive {'DOWN', Monitor, process, Policy, killed} -> ok
        after 5000 -> exit(no_killed_down)
        end,
        Reported = take_report(Policy),
        _ = replacement(Policy),
        true = unregister(native_crash_checker),
        checks([{killed_quietly, Reported =:= none}])
    end).

quiet_exit(Reason) ->
    {Policy, _, _, _} = identity_of(crash_report_policy),
    stop_policy(Policy, Reason),
    Reported = take_report(Policy),
    _ = replacement(Policy),
    Reported =:= none.

identity_of(Name) ->
    gen_server:call(Name, identity).

%% The caller sees the exit, then the 'DOWN' arrives.
stop_policy(Policy, Reason) ->
    Monitor = monitor(process, Policy),
    try gen_server:call(Policy, {stop, Reason}) of
        Reply -> exit({stop_replied, Reply})
    catch exit:{Reason, {gen_server, call, _}} -> ok
    end,
    receive {'DOWN', Monitor, process, Policy, Reason} -> ok
    after 5000 -> exit({no_down, Reason})
    end.

%% The policy's crash report, which its handler sent before the 'DOWN'.
take_report(Policy) ->
    receive
        {native_crash_report, #{msg := {report, #{label := {proc_lib, crash}} = Report},
                                meta := #{pid := Policy} = Meta}} ->
            {report, Report, Meta}
    after 0 -> none
    end.

report_checks(none, _, _) ->
    [{crash_report, none}];
report_checks({report, #{report := [Info, _]}, Meta}, {Policy, GL, Ancestors, {M, F, A}}, Reason) ->
    [{meta_gl, maps:get(gl, Meta, missing) =:= GL},
     {pid, lists:keyfind(pid, 1, Info) =:= {pid, Policy}},
     {registered_name,
      lists:keyfind(registered_name, 1, Info) =:= {registered_name, crash_report_policy}},
     {initial_call, case lists:keyfind(initial_call, 1, Info) of
                        {initial_call, {M, F, Args}} -> length(Args) =:= A;
                        Other -> Other
                    end},
     {ancestors, lists:keyfind(ancestors, 1, Info) =:= {ancestors, Ancestors}},
     %% The stack the exit was raised from, ending in proc_lib's frame.
     {error_info, case lists:keyfind(error_info, 1, Info) of
                      {error_info, {exit, Reason, [_ | _] = Stack}} ->
                          element(1, lists:last(Stack)) =:= proc_lib;
                      Other -> Other
                  end},
     {links, case lists:keyfind(links, 1, Info) of
                 {links, Links} -> lists:member(whereis(native_crash_sup), Links);
                 Other -> Other
             end},
     {trap_exit, lists:keyfind(trap_exit, 1, Info) =:= {trap_exit, false}},
     {status, lists:keyfind(status, 1, Info) =:= {status, running}},
     {messages, lists:keyfind(messages, 1, Info) =:= {messages, []}},
     {dictionary, case lists:keyfind(dictionary, 1, Info) of
                      {dictionary, Dict} -> is_list(Dict);
                      Other -> Other
                  end}].

neighbour_checks([{neighbour, Info}], Neighbour, Policy) ->
    Expect = [{pid, Neighbour},
              {registered_name, []},
              {initial_call, {?MODULE, neighbour_wait, ['Argument__1']}},
              {current_function, {?MODULE, neighbour_wait, 1}},
              {ancestors, [Policy]},
              {message_queue_len, 0},
              {links, [Policy]},
              {trap_exit, false},
              {status, waiting}],
    [{Key, lists:keyfind(Key, 1, Info) =:= {Key, Value}} || {Key, Value} <- Expect]
    ++ [{current_stacktrace, case lists:keyfind(current_stacktrace, 1, Info) of
                                 {current_stacktrace, [{?MODULE, neighbour_wait, 1, _} | _]} -> true;
                                 Other -> Other
                             end}];
neighbour_checks(Neighbours, _, _) ->
    [{neighbours, Neighbours}].

checks(Checks) ->
    case [{failed, Check, Observed} || {Check, Observed} <- Checks, Observed =/= true] of
        [] -> ok;
        Failed -> Failed
    end.

replacement(Old) ->
    replacement(Old, erlang:monotonic_time(millisecond) + 5000).

replacement(Old, Deadline) ->
    case whereis(crash_report_policy) of
        New when is_pid(New), New =/= Old -> New;
        _ ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> replacement(Old, Deadline) end
    end.

await_status(Pid, Status, Tries) ->
    case process_info(Pid, status) of
        {status, Status} -> ok;
        _ when Tries > 0 -> receive after 1 -> await_status(Pid, Status, Tries - 1) end;
        Other -> {not_waiting, Other}
    end.

with_handler(Check) ->
    ok = logger:add_handler(native_crash_probe, ?MODULE, #{config => #{observer => self()}}),
    try Check()
    after logger:remove_handler(native_crash_probe)
    end.

adding_handler(Config) -> {ok, Config}.
removing_handler(_) -> ok.
log(Event, #{config := #{observer := Observer}}) -> Observer ! {native_crash_report, Event}.
