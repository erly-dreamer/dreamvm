%% Fixed-work consumer for selected per-call profile admission.
%%
%% Every row executes the same allocating work/2 recursion. The coordinator
%% creates the requested real OTP session profiles, releases all workers only
%% after their patterns and process associations are installed, checks exact
%% call totals, destroys the sessions, and observes normal worker termination.
%% call_count is deliberately process-agnostic; call_time and call_memory
%% require the worker's session-scoped call association. The threaded row uses
%% DREAM's selected spawn_opt/4 scheduler option to place four workers on four
%% homes. Each worker checks and reports its actual scheduler ID. Every work
%% call scans the same shared session registry while each worker's time/memory
%% sessions select only that caller.
%%
%% OTP source: lib/kernel/src/trace.erl (session-scoped trace APIs) and
%% erts/emulator/beam/beam_bp.c (trace_info call_time/call_memory tuples).
-module(profile_admission_probe).
-export([run/3, worker/4, work/2]).

-define(MFA, {?MODULE, work, 2}).
-define(WAIT_MS, 30000).

run(Mode, N, WorkerCount)
  when is_integer(N), N > 0,
       is_integer(WorkerCount), WorkerCount > 0 ->
    true = supported_shape(Mode, WorkerCount),
    Parent = self(),
    Workers = spawn_workers(1, WorkerCount, Parent, Mode, N, []),
    Ready = collect_ready(Workers, WorkerCount, []),
    send_run(Ready, Parent),
    Results = collect_done(Workers, WorkerCount, []),
    OrderedReady = sort_ready(Ready),
    OrderedResults = sort_results(Results),
    CountCalls = profile_values(OrderedReady, call_count),
    TimeCalls = profile_values(OrderedReady, call_time),
    MemoryCalls = profile_values(OrderedReady, call_memory),
    MemoryPositive = memory_positive(OrderedReady),
    true = CountCalls =:= expected_count_values(Mode, N, WorkerCount),
    true = TimeCalls =:= expected_time_values(Mode, N, WorkerCount),
    true = MemoryCalls =:= expected_memory_values(Mode, N, WorkerCount),
    true = MemoryPositive =:= expected_memory_positive(Mode, WorkerCount),
    Sessions = all_sessions(OrderedReady),
    Destroyed = destroy_sessions(Sessions),
    true = Destroyed =:= length(Sessions),
    send_stop(OrderedReady, Parent),
    true = collect_normal_down(Workers, WorkerCount),
    {profile_admission, Mode, N, WorkerCount, OrderedResults,
     CountCalls, TimeCalls, MemoryCalls, MemoryPositive, Destroyed, true};
run(_, _, _) ->
    erlang:error(badarg).

supported_shape(threaded_mixed, 4) -> true;
supported_shape(threaded_mixed, _) -> false;
supported_shape(off, 1) -> true;
supported_shape(count, 1) -> true;
supported_shape(unassociated, 1) -> true;
supported_shape(time, 1) -> true;
supported_shape(memory, 1) -> true;
supported_shape(mixed, 1) -> true;
supported_shape(_, _) -> false.

spawn_workers(Index, Count, _Parent, _Mode, _N, Acc) when Index > Count ->
    reverse(Acc, []);
spawn_workers(Index, Count, Parent, Mode, N, Acc) ->
    Options = case Mode of
        threaded_mixed -> [monitor, {scheduler, Index}];
        _ -> [monitor]
    end,
    {Pid, Ref} = spawn_opt(?MODULE, worker, [Parent, Mode, N, Index], Options),
    spawn_workers(Index + 1, Count, Parent, Mode, N,
                  [{Index, Pid, Ref} | Acc]).

worker(Parent, Mode, N, Index) ->
    Home = erlang:system_info(scheduler_id),
    true = Home =:= expected_home(Mode, Index),
    Sessions = open_sessions(Parent, Mode, Index),
    Parent ! {profile_ready, self(), Index, Home, Sessions},
    receive
        {profile_run, Parent} -> ok
    after ?WAIT_MS ->
        erlang:error(profile_run_timeout)
    end,
    Result = work(N, []),
    stop_process_traces(Sessions),
    Parent ! {profile_done, self(), Index, Home, Result},
    receive
        {profile_stop, Parent} -> ok
    after ?WAIT_MS ->
        erlang:error(profile_stop_timeout)
    end.

open_sessions(Parent, Mode, Index) ->
    open_sessions(session_specs(Mode), Parent, Index, []).

open_sessions([], _Parent, _Index, Acc) -> reverse(Acc, []);
open_sessions([{Class, Associated} | Rest], Parent, Index, Acc) ->
    Name = session_name(Class, Index),
    Session = erts_internal:trace_session_create(Name, Parent, []),
    1 = erts_internal:trace_pattern(Session, ?MFA, true, [Class]),
    case Associated of
        true -> 1 = erts_internal:trace(Session, self(), true, [call, silent]);
        false -> ok
    end,
    open_sessions(Rest, Parent, Index,
                  [{Class, Session, Associated} | Acc]).

session_specs(off) -> [];
session_specs(count) -> [{call_count, false}];
session_specs(unassociated) -> [{call_time, false}, {call_memory, false}];
session_specs(time) -> [{call_time, true}];
session_specs(memory) -> [{call_memory, true}];
session_specs(mixed) ->
    [{call_count, false}, {call_time, true}, {call_memory, true}];
session_specs(threaded_mixed) -> session_specs(mixed).

expected_home(threaded_mixed, Index) -> Index;
expected_home(_Mode, _Index) -> 1.

session_name(call_count, 1) -> profile_admission_count_1;
session_name(call_count, 2) -> profile_admission_count_2;
session_name(call_count, 3) -> profile_admission_count_3;
session_name(call_count, 4) -> profile_admission_count_4;
session_name(call_time, 1) -> profile_admission_time_1;
session_name(call_time, 2) -> profile_admission_time_2;
session_name(call_time, 3) -> profile_admission_time_3;
session_name(call_time, 4) -> profile_admission_time_4;
session_name(call_memory, 1) -> profile_admission_memory_1;
session_name(call_memory, 2) -> profile_admission_memory_2;
session_name(call_memory, 3) -> profile_admission_memory_3;
session_name(call_memory, 4) -> profile_admission_memory_4.

stop_process_traces([]) -> ok;
stop_process_traces([{_Class, Session, true} | Rest]) ->
    _ = erts_internal:trace(Session, self(), false, [call]),
    stop_process_traces(Rest);
stop_process_traces([_ | Rest]) ->
    stop_process_traces(Rest).

collect_ready(_Workers, 0, Acc) -> Acc;
collect_ready(Workers, Remaining, Acc) ->
    receive
        {profile_ready, Pid, Index, Home, Sessions} ->
            true = worker_known(Workers, Pid, Index),
            false = ready_seen(Acc, Pid),
            collect_ready(Workers, Remaining - 1,
                          [{Index, Pid, Home, Sessions} | Acc]);
        {'DOWN', Ref, process, Pid, Reason} ->
            erlang:error({worker_failed_before_ready, Pid, Ref, Reason})
    after ?WAIT_MS ->
        erlang:error(profile_ready_timeout)
    end.

send_run([], _Parent) -> ok;
send_run([{_Index, Pid, _Home, _Sessions} | Rest], Parent) ->
    Pid ! {profile_run, Parent},
    send_run(Rest, Parent).

collect_done(_Workers, 0, Acc) -> Acc;
collect_done(Workers, Remaining, Acc) ->
    receive
        {profile_done, Pid, Index, Home, Result} ->
            true = worker_known(Workers, Pid, Index),
            false = done_seen(Acc, Pid),
            collect_done(Workers, Remaining - 1,
                         [{Index, Pid, Home, Result} | Acc]);
        {'DOWN', Ref, process, Pid, Reason} ->
            erlang:error({worker_failed_before_done, Pid, Ref, Reason})
    after ?WAIT_MS ->
        erlang:error(profile_done_timeout)
    end.

worker_known([], _Pid, _Index) -> false;
worker_known([{Index, Pid, _Ref} | _], Pid, Index) -> true;
worker_known([_ | Rest], Pid, Index) -> worker_known(Rest, Pid, Index).

ready_seen([], _Pid) -> false;
ready_seen([{_Index, Pid, _Home, _Sessions} | _], Pid) -> true;
ready_seen([_ | Rest], Pid) -> ready_seen(Rest, Pid).

done_seen([], _Pid) -> false;
done_seen([{_Index, Pid, _Home, _Result} | _], Pid) -> true;
done_seen([_ | Rest], Pid) -> done_seen(Rest, Pid).

sort_ready(Ready) -> insertion_sort_ready(Ready, []).

insertion_sort_ready([], Acc) -> Acc;
insertion_sort_ready([Item | Rest], Acc) ->
    insertion_sort_ready(Rest, insert_ready(Item, Acc)).

insert_ready(Item, []) -> [Item];
insert_ready({Index, _, _, _} = Item, [{Next, _, _, _} = Head | Rest])
  when Index < Next -> [Item, Head | Rest];
insert_ready(Item, [Head | Rest]) -> [Head | insert_ready(Item, Rest)].

sort_results(Results) -> insertion_sort_results(Results, []).

insertion_sort_results([], Acc) -> Acc;
insertion_sort_results([Item | Rest], Acc) ->
    insertion_sort_results(Rest, insert_result(Item, Acc)).

insert_result(Item, []) -> [Item];
insert_result({Index, _, _, _} = Item, [{Next, _, _, _} = Head | Rest])
  when Index < Next -> [Item, Head | Rest];
insert_result(Item, [Head | Rest]) -> [Head | insert_result(Item, Rest)].

profile_values(Ready, Class) ->
    profile_values(Ready, Class, []).

profile_values([], _Class, Acc) -> reverse(Acc, []);
profile_values([{_Index, _Pid, _Home, Sessions} | Rest], Class, Acc) ->
    Next = profile_values_in_row(Sessions, Class, Acc),
    profile_values(Rest, Class, Next).

profile_values_in_row([], _Class, Acc) -> Acc;
profile_values_in_row([{Class, Session, _Associated} | Rest], Class, Acc) ->
    profile_values_in_row(Rest, Class, [profile_hits(Session, Class) | Acc]);
profile_values_in_row([_ | Rest], Class, Acc) ->
    profile_values_in_row(Rest, Class, Acc).

profile_hits(Session, call_count) ->
    case erts_internal:trace_info(Session, ?MFA, call_count) of
        {call_count, Count} when is_integer(Count) -> Count;
        Other -> erlang:error({unexpected_call_count_info, Other})
    end;
profile_hits(Session, call_time) ->
    case erts_internal:trace_info(Session, ?MFA, call_time) of
        {call_time, Rows} when is_list(Rows) -> time_row_calls(Rows, 0);
        {call_time, false} -> 0;
        Other -> erlang:error({unexpected_call_time_info, Other})
    end;
profile_hits(Session, call_memory) ->
    case erts_internal:trace_info(Session, ?MFA, call_memory) of
        {call_memory, Rows} when is_list(Rows) -> memory_row_calls(Rows, 0);
        {call_memory, false} -> 0;
        Other -> erlang:error({unexpected_call_memory_info, Other})
    end.

memory_positive(Ready) -> memory_positive(Ready, []).

memory_positive([], Acc) -> reverse(Acc, []);
memory_positive([{_Index, _Pid, _Home, Sessions} | Rest], Acc) ->
    Next = memory_positive_in_row(Sessions, Acc),
    memory_positive(Rest, Next).

memory_positive_in_row([], Acc) -> Acc;
memory_positive_in_row([{call_memory, Session, _Associated} | Rest], Acc) ->
    memory_positive_in_row(Rest,
                           [memory_row_words(Session) > 0 | Acc]);
memory_positive_in_row([_ | Rest], Acc) ->
    memory_positive_in_row(Rest, Acc).

memory_row_words(Session) ->
    case erts_internal:trace_info(Session, ?MFA, call_memory) of
        {call_memory, Rows} when is_list(Rows) -> memory_row_words(Rows, 0);
        {call_memory, false} -> 0;
        Other -> erlang:error({unexpected_call_memory_info, Other})
    end.

time_row_calls([], Acc) -> Acc;
time_row_calls([{_Pid, Calls, _Seconds, _Microseconds} | Rest], Acc) ->
    time_row_calls(Rest, Acc + Calls).

memory_row_calls([], Acc) -> Acc;
memory_row_calls([{_Pid, Calls, _Words} | Rest], Acc) ->
    memory_row_calls(Rest, Acc + Calls).

memory_row_words([], Acc) -> Acc;
memory_row_words([{_Pid, _Calls, Words} | Rest], Acc) ->
    memory_row_words(Rest, Acc + Words).

expected_count_values(Mode, N, Workers) ->
    case count_session_count(Mode, Workers) of
        0 -> [];
        SessionCount -> repeat(SessionCount, Workers * (N + 1), [])
    end.

expected_time_values(Mode, N, Workers) ->
    case time_session_count(Mode, Workers) of
        0 -> [];
        SessionCount when Mode =:= unassociated -> repeat(SessionCount, 0, []);
        SessionCount -> repeat(SessionCount, N + 1, [])
    end.

expected_memory_values(Mode, N, Workers) ->
    case memory_session_count(Mode, Workers) of
        0 -> [];
        SessionCount when Mode =:= unassociated -> repeat(SessionCount, 0, []);
        SessionCount -> repeat(SessionCount, N + 1, [])
    end.

expected_memory_positive(Mode, Workers) ->
    case memory_session_count(Mode, Workers) of
        0 -> [];
        SessionCount when Mode =:= unassociated -> repeat(SessionCount, false, []);
        SessionCount -> repeat(SessionCount, true, [])
    end.

count_session_count(count, _Workers) -> 1;
count_session_count(mixed, _Workers) -> 1;
count_session_count(threaded_mixed, Workers) -> Workers;
count_session_count(_Mode, _Workers) -> 0.

time_session_count(unassociated, _Workers) -> 1;
time_session_count(time, _Workers) -> 1;
time_session_count(mixed, _Workers) -> 1;
time_session_count(threaded_mixed, Workers) -> Workers;
time_session_count(_Mode, _Workers) -> 0.

memory_session_count(unassociated, _Workers) -> 1;
memory_session_count(memory, _Workers) -> 1;
memory_session_count(mixed, _Workers) -> 1;
memory_session_count(threaded_mixed, Workers) -> Workers;
memory_session_count(_Mode, _Workers) -> 0.

all_sessions(Ready) -> all_sessions(Ready, []).

all_sessions([], Acc) -> reverse(Acc, []);
all_sessions([{_Index, _Pid, _Home, Sessions} | Rest], Acc) ->
    all_sessions(Rest, append(Sessions, Acc)).

append([], Acc) -> Acc;
append([Head | Rest], Acc) -> append(Rest, [Head | Acc]).

destroy_sessions([]) -> 0;
destroy_sessions([{_Class, Session, _Associated} | Rest]) ->
    true = erts_internal:trace_session_destroy(Session),
    1 + destroy_sessions(Rest).

send_stop([], _Parent) -> ok;
send_stop([{_Index, Pid, _Home, _Sessions} | Rest], Parent) ->
    Pid ! {profile_stop, Parent},
    send_stop(Rest, Parent).

collect_normal_down(_Workers, 0) -> true;
collect_normal_down(Workers, Remaining) ->
    receive
        {'DOWN', Ref, process, Pid, normal} ->
            true = worker_monitor_known(Workers, Pid, Ref),
            collect_normal_down(Workers, Remaining - 1);
        {'DOWN', Ref, process, Pid, Reason} ->
            erlang:error({worker_abnormal_exit, Pid, Ref, Reason})
    after ?WAIT_MS ->
        erlang:error(profile_worker_exit_timeout)
    end.

worker_monitor_known([], _Pid, _Ref) -> false;
worker_monitor_known([{_Index, Pid, Ref} | _], Pid, Ref) -> true;
worker_monitor_known([_ | Rest], Pid, Ref) ->
    worker_monitor_known(Rest, Pid, Ref).

work(0, Acc) -> length_acc(Acc, 0);
work(N, Acc) when is_integer(N), N > 0 -> work(N - 1, [N | Acc]).

length_acc([], Acc) -> Acc;
length_acc([_ | Rest], Acc) -> length_acc(Rest, Acc + 1).

repeat(0, _Value, Acc) -> reverse(Acc, []);
repeat(Count, Value, Acc) -> repeat(Count - 1, Value, [Value | Acc]).

reverse([], Acc) -> Acc;
reverse([Head | Rest], Acc) -> reverse(Rest, [Head | Acc]).
