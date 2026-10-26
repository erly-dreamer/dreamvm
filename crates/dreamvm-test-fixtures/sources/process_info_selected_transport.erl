%% Real-BEAM endpoints for deterministic selected process-info transport tests.
%%
%% The Rust oracle owns process placement and scheduler order. It spawns
%% target/1 on one scheduler and a probe on another, then drives each requester
%% until its signal has been staged before deciding which target-side signal
%% comes next. This keeps cutoff, terminal, and caller-ingress assertions out
%% of a timing-sensitive all-Erlang driver.
%%
%% OTP 29.0.5 is the compatibility authority. The target starts receive-parked
%% after publishing {target_ready, Target}. An ordinary marker is acknowledged
%% as {target_marker, Target, Marker}, which lets the oracle prove whether it
%% was inside or after the process-info request cutoff. The marker protocol has
%% an explicit reply pid so the observer need not be the process that spawned
%% the target.
%%
%% probe/3 invokes the real erlang:process_info/2 BIF as a non-tail external
%% call and publishes the result only after the selected request/reply path has
%% resumed its caller. probe_tail/2 returns the same BIF directly, pinning the
%% tail external-call continuation. self_status/1 exercises both the singleton
%% and list forms against the running caller itself.
%%
%% probe_with_prequeued_marker/4 first queues an ordinary message to itself.
%% After process_info/2 resumes, a selective receive must recover that exact
%% message. The returned `preserved` atom proves the process-info reply did not
%% consume or discard the caller's already queued ordinary message.
%%
%% killer/2 and the paired ordering helpers preserve the real erlang:exit/2
%% shape for legacy/default parity coverage. Selected exit/2 is outside the
%% direct ProcessBIF continuation cut, whose trapped and fatal tests instead
%% inject the production exit-signal shape at the scheduler owner boundary.
%%
%% hibernated_target/1 and suspend_then_probe/3 cover two targets that cannot
%% run ordinary user code to serve the request. sensitive_target/1 retains one
%% unmatched message plus one dictionary entry while the sensitive flag is set,
%% pinning OTP's combined-list scrubbing without losing the singleton physical
%% message_queue_len distinction.
%%
%% await_one/0 is a minimal observer. The Rust harness can spawn it on either
%% scheduler and pass its pid as ReadyTo or ReplyTo; its exit value is the first
%% message it receives.
-module(process_info_selected_transport).
-export([pending_initial_call_contract/0, foreign_query_contract/0, probe_receipt/2, target/1, marker/3, marker_then_stop/3, probe/3, probe_tail/2, display_tail/1, probe_trapped_exit/2, self_status/1, self_query_contract/0, self_query_receive_probe/0, populated_query_contract/0,
         probe_with_prequeued_marker/4, killer/2,
         request_then_kill/3, kill_then_request/3, hibernated_target/1,
         hibernated_target_resume/1, suspend_then_probe/3,
         sensitive_target/1, gc_requester/1, await_one/0,
         snapshot_target/2, snapshot_stack_target/2,
         snapshot_peer/1, snapshot_mark/1, snapshot_queries/4,
         port_relationship_target/1, port_relationship_close/2,
         port_relationship_stop/2, port_relationship_peer/0]).

target(ReadyTo) ->
    ReadyTo ! {target_ready, self()},
    target_loop().

target_loop() ->
    receive
        {marker, ReplyTo, Marker} ->
            ReplyTo ! {target_marker, self(), Marker},
            target_loop();
        {stop, ReplyTo} ->
            ReplyTo ! {target_stopped, self()},
            ok;
        stop ->
            ok
    end.

marker(ReplyTo, Target, Marker) ->
    Target ! {marker, ReplyTo, Marker},
    {marker_sent, self(), Target, Marker}.

%% Keep a consumed marker from hiding an overtaken request: the same sender's
%% stop is then still queued or the target has already exited.
marker_then_stop(ReplyTo, Target, Marker) ->
    Target ! {marker, ReplyTo, Marker},
    Target ! stop,
    {marker_then_stop_sent, self(), Target, Marker}.

probe(ReplyTo, Target, Items) ->
    Result = erlang:process_info(Target, Items),
    Envelope = {process_info_reply, self(), Target, Result},
    ReplyTo ! Envelope,
    Envelope.

probe_tail(Target, Item) ->
    erlang:process_info(Target, Item).

%% Generic introspection futures remain exercised through their real provider.
display_tail(Target) -> erts_internal:process_display(Target, backtrace).

probe_trapped_exit(Target, Item) ->
    Result = erlang:process_info(Target, Item),
    receive
        {'EXIT', Target, system_limit} = Exit -> {Result, Exit}
    end.

%% Force one real major collection while Target retains another ProcessBIF's
%% receive continuation. The literal request identifier avoids the separate
%% dynamic-ID detach path and gives the Rust harness one exact expected reply.
gc_requester(Target) ->
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, 93104, major}
    ),
    receive
        {garbage_collect, 93104, true} -> ok
    end.

self_status(ReplyTo) ->
    Singleton = erlang:process_info(self(), status),
    Listed = erlang:process_info(self(), [status]),
    Envelope = {self_status_reply, self(), Singleton, Listed},
    ReplyTo ! Envelope,
    Envelope.

%% A direct self query retains its current slot, and captures reductions
%% before applying its item debit. Validation runs outside measured calls.
self_query_contract() ->
    self_query_worker(fun self_query_contract_worker/0).

self_query_worker(F) ->
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() -> Parent ! {self(), F()} end,
                          [monitor, {min_heap_size, 1000000},
                           {min_bin_vheap_size, 1000000}]),
    receive
        {Pid, Result} -> Result;
        {'DOWN', Ref, process, Pid, Reason} -> erlang:error({self_query_worker, Reason})
    after 30000 ->
        exit(Pid, kill),
        erlang:error(self_query_worker_timeout)
    end.

self_query_contract_worker() ->
    {garbage_collection, GcBefore} = erlang:process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcBefore),
    put(self_query_key, {retained, [one, two, three]}),
    self() ! self_query_first,
    self() ! self_query_second,
    {messages, [self_query_first, self_query_second]} =
        erlang:process_info(self(), messages),
    {message_queue_len, 2} = erlang:process_info(self(), message_queue_len),
    {status, running} = self_query_tail(status),
    {AllReceipt, AllBefore, All} = self_query_measure(fun self_query_all_tail/0),
    {reductions, AllSnapshot} = lists:keyfind(reductions, 1, All),
    {dictionary, Dictionary} = lists:keyfind(dictionary, 1, All),
    {self_query_key, {retained, [one, two, three]}} =
        lists:keyfind(self_query_key, 1, Dictionary),
    Keys = [status, status, {dictionary, self_query_key},
            {dictionary, self_query_key}, reductions],
    {ListReceipt, ListBefore, Listed} = self_query_measure(
        fun() -> self_query_tail(Keys) end),
    [{status, running}, {status, running},
     {{dictionary, self_query_key}, {retained, [one, two, three]}},
     {{dictionary, self_query_key}, {retained, [one, two, three]}},
     {reductions, ListSnapshot}] = Listed,
    {garbage_collection, GcAfter} = erlang:process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcAfter),
    false = process_flag(sensitive, true),
    [{messages, []}, {message_queue_len, 0}, {dictionary, []}] =
        erlang:process_info(self(), [messages, message_queue_len, dictionary]),
    {message_queue_len, 2} = erlang:process_info(self(), message_queue_len),
    true = process_flag(sensitive, false),
    Badarg = try erlang:process_info(self(), [status | invalid_tail]) of
                 _ -> unexpected_success
             catch error:badarg -> badarg end,
    badarg = Badarg,
    receive self_query_first -> ok end,
    receive self_query_second -> ok end,
    erase(self_query_key),
    {self_queries, [Key || {Key, _} <- All],
     {AllReceipt, AllSnapshot - AllBefore},
     {ListReceipt, ListSnapshot - ListBefore}, Badarg}.

%% Exercise the collection-charge floors and retain each original measured
%% counter. Result checks and GC observations stay outside the intervals.
populated_query_contract() ->
    self_query_worker(fun populated_query_worker/0).

populated_query_worker() ->
    {garbage_collection, GcBefore} = erlang:process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcBefore),
    {Three, Peers3} = populated_query_stage(1, 3, []),
    {Four, Peers4} = populated_query_stage(4, 4, Peers3),
    {Eight, Peers8} = populated_query_stage(5, 8, Peers4),
    Keys = populated_query_keys(),
    false = process_flag(sensitive, true),
    Sensitive = populated_query_receipt(Keys, 8, true),
    true = process_flag(sensitive, false),
    on_heap = process_flag(message_queue_data, off_heap),
    OffHeap = populated_query_receipt(Keys, 8, false),
    off_heap = process_flag(message_queue_data, on_heap),
    Clamp = populated_query_clamp(),
    Foreign = populated_foreign_values(),
    {garbage_collection, GcAfter} = erlang:process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcAfter),
    lists:foreach(fun(Pid) ->
                      true = erlang:resume_process(Pid),
                      Pid ! population_stop
                  end, Peers8),
    {populated_queries, Three, Four, Eight, Sensitive, OffHeap, Clamp, Foreign}.

populated_query_stage(From, To, Peers) ->
    populate_query_data(From, To),
    Owner = self(),
    NewPeers = [spawn_link(fun() ->
                              %% The worker's parent already monitors it.
                              %% Omit one peer monitor to keep every count To.
                              case I of
                                  1 -> ok;
                                  _ -> erlang:monitor(process, Owner)
                              end,
                              Owner ! {population_ready, self()},
                              receive population_stop -> ok end
                          end) || I <- lists:seq(From, To)],
    lists:foreach(fun(Pid) ->
                      erlang:monitor(process, Pid),
                      receive {population_ready, Pid} -> ok end,
                      true = erlang:suspend_process(Pid)
                  end, NewPeers),
    {AllReceipt, AllBefore, All} = self_query_measure(fun self_query_all_tail/0),
    {reductions, AllSnapshot} = lists:keyfind(reductions, 1, All),
    To = length(element(2, lists:keyfind(links, 1, All))),
    To = length(element(2, lists:keyfind(dictionary, 1, All))),
    To = length(element(2, lists:keyfind(suspending, 1, All))),
    {message_queue_len, To} = lists:keyfind(message_queue_len, 1, All),
    Listed = populated_query_receipt(populated_query_keys(), To, false),
    {{{AllReceipt, AllSnapshot - AllBefore}, Listed}, Peers ++ NewPeers}.

populate_query_data(From, To) ->
    lists:foreach(fun(I) ->
                      put({population, I}, {value, I}),
                      self() ! {population_message, I}
                  end, lists:seq(From, To)).

populated_query_keys() ->
    [messages, messages, links, monitors, monitored_by, suspending,
     dictionary, dictionary, memory, total_heap_size, magic_ref,
     {dictionary, {population, 1}}, {dictionary, {population, 1}}, reductions].

populated_query_receipt(Keys, Count, Sensitive) ->
    {Receipt, Before, Result} = self_query_measure(fun() -> self_query_tail(Keys) end),
    {reductions, Snapshot} = lists:keyfind(reductions, 1, Result),
    ExpectedCount = case Sensitive of true -> 0; false -> Count end,
    ExpectedCount = length(element(2, lists:keyfind(messages, 1, Result))),
    ExpectedCount = length(element(2, lists:keyfind(dictionary, 1, Result))),
    Count = length(element(2, lists:keyfind(links, 1, Result))),
    Count = length(element(2, lists:keyfind(monitors, 1, Result))),
    Count = length(element(2, lists:keyfind(monitored_by, 1, Result))),
    Count = length(element(2, lists:keyfind(suspending, 1, Result))),
    {Receipt, Snapshot - Before}.

populated_query_clamp() ->
    lists:foreach(fun(I) -> put({population, I}, {value, I}) end,
                  lists:seq(9, 1024)),
    %% Each bump is independently valid on both engines. A fresh turn and
    %% these debits leave less allowance than the dictionary's actual work.
    erlang:yield(),
    true = erlang:bump_reductions(2000),
    true = erlang:bump_reductions(1900),
    {reductions, Before} = erlang:process_info(self(), reductions),
    [{dictionary, Dictionary}, {reductions, Snapshot}] =
        erlang:process_info(self(), [dictionary, reductions]),
    {reductions, After} = erlang:process_info(self(), reductions),
    1024 = length(Dictionary),
    {After - Before, Snapshot - Before}.

%% OTP forces these populated keys through its process-info signal path.
%% That path bills target signal service, not a universal caller item invoice.
%% Compare original caller counter differences and require each query form to
%% retain the same receipt as target cardinality crosses its charge floors.
populated_foreign_values() ->
    Parent = self(),
    {Target, Ref} = spawn_opt(fun() -> populated_foreign_target(Parent) end,
                             [monitor, {min_heap_size, 1000000},
                              {min_bin_vheap_size, 1000000}]),
    receive {population_target_ready, Target, 3} -> ok end,
    Three = populated_foreign_receipts(Target, 3),
    Target ! {population_grow, 4},
    receive {population_target_ready, Target, 4} -> ok end,
    Four = populated_foreign_receipts(Target, 4),
    Three = Four,
    Target ! {population_grow, 8},
    receive {population_target_ready, Target, 8} -> ok end,
    Eight = populated_foreign_receipts(Target, 8),
    Four = Eight,
    Target ! population_stop,
    receive
        {population_target_stopped, Target} -> ok;
        {'DOWN', Ref, process, Target, Reason} -> erlang:error({population_target, Reason})
    end,
    {foreign_queries, [{3, Three}, {4, Four}, {8, Eight}]}.

populated_foreign_target(Parent) ->
    populate_query_data(1, 3),
    {garbage_collection, GcBefore} = erlang:process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcBefore),
    Parent ! {population_target_ready, self(), 3},
    populated_foreign_target_loop(Parent, 3, MinorGcs).

populated_foreign_target_loop(Parent, Count, MinorGcs) ->
    receive
        {population_grow, To} ->
            populate_query_data(Count + 1, To),
            Parent ! {population_target_ready, self(), To},
            populated_foreign_target_loop(Parent, To, MinorGcs);
        population_stop ->
            {garbage_collection, GcAfter} = erlang:process_info(self(), garbage_collection),
            MinorGcs = lists:keyfind(minor_gcs, 1, GcAfter),
            Parent ! {population_target_stopped, self()}
    end.

populated_foreign_receipts(Target, Count) ->
    {AllReceipt, _, All} = self_query_measure(fun() -> erlang:process_info(Target) end),
    Count = length(element(2, lists:keyfind(dictionary, 1, All))),
    {message_queue_len, Count} = lists:keyfind(message_queue_len, 1, All),
    {ListReceipt, _, Result} = self_query_measure(fun() ->
        erlang:process_info(Target, [messages, messages, dictionary, dictionary])
    end),
    [{messages, Messages}, {messages, Messages},
     {dictionary, Dictionary}, {dictionary, Dictionary}] = Result,
    Messages = [{population_message, I} || I <- lists:seq(1, Count)],
    ExpectedDictionary = [{{population, I}, {value, I}} || I <- lists:seq(1, Count)],
    ExpectedDictionary = lists:sort(Dictionary),
    {AllReceipt, ListReceipt}.

self_query_receive_probe() ->
    self() ! first,
    self() ! second,
    receive_self_probe:run().

self_query_all_tail() ->
    erlang:process_info(self()).

self_query_tail(Keys) ->
    erlang:process_info(self(), Keys).

self_query_measure(F) ->
    {reductions, Before} = erlang:process_info(self(), reductions),
    Result = F(),
    {reductions, After} = erlang:process_info(self(), reductions),
    {After - Before, Before, Result}.

probe_with_prequeued_marker(ReplyTo, Target, Items, Marker) ->
    Queued = {caller_marker, Marker},
    self() ! Queued,
    Result = erlang:process_info(Target, Items),
    Preserved = receive
                    Queued -> preserved
                after 0 ->
                    missing
                end,
    Envelope = {process_info_reply_with_caller_marker, self(), Target,
                Result, Marker, Preserved},
    ReplyTo ! Envelope,
    Envelope.

killer(ReplyTo, Target) ->
    Result = erlang:exit(Target, kill),
    Envelope = {kill_reply, self(), Target, Result},
    ReplyTo ! Envelope,
    Envelope.

request_then_kill(ReplyTo, Target, Items) ->
    InfoResult = erlang:process_info(Target, Items),
    KillResult = erlang:exit(Target, kill),
    Envelope = {request_then_kill_reply, self(), Target,
                InfoResult, KillResult},
    ReplyTo ! Envelope,
    Envelope.

kill_then_request(ReplyTo, Target, Items) ->
    KillResult = erlang:exit(Target, kill),
    InfoResult = erlang:process_info(Target, Items),
    Envelope = {kill_then_request_reply, self(), Target,
                KillResult, InfoResult},
    ReplyTo ! Envelope,
    Envelope.

hibernated_target(ReadyTo) ->
    ReadyTo ! {hibernated_ready, self()},
    erlang:hibernate(?MODULE, hibernated_target_resume, [ReadyTo]).

hibernated_target_resume(ReadyTo) ->
    erlang:hibernate(?MODULE, hibernated_target_resume, [ReadyTo]).

suspend_then_probe(ReplyTo, Target, Items) ->
    SuspendResult = erlang:suspend_process(Target),
    InfoResult = erlang:process_info(Target, Items),
    Envelope = {suspend_then_probe_reply, self(), Target,
                SuspendResult, InfoResult},
    ReplyTo ! Envelope,
    Envelope.

sensitive_target(ReadyTo) ->
    false = erlang:process_flag(sensitive, true),
    put(secret_key, secret_value),
    self() ! secret_message,
    ReadyTo ! {sensitive_ready, self()},
    receive
        stop -> ok
    end.

await_one() ->
    receive
        Message -> Message
    end.

%% Real Port monitor relationship control for the selected process-info path.
%% The Rust Scheduler test reads these runtime-created identities from the
%% ready message; no PID, Port or monitor reference is reconstructed there.
port_relationship_target(ReadyTo) ->
    false = process_flag(trap_exit, true),
    Port = erlang:open_port({spawn_executable, "/bin/cat"}, [binary]),
    true = erlang:link(Port),
    Peer = spawn(?MODULE, port_relationship_peer, []),
    PeerRef = erlang:monitor(process, Peer),
    PortRef = erlang:monitor(port, Port),
    ReadyTo ! {port_relationship_ready, self(), Port, Peer},
    port_relationship_open_wait(Port, PortRef, Peer, PeerRef).

port_relationship_peer() ->
    receive
        stop -> ok
    end.

port_relationship_open_wait(Port, PortRef, Peer, PeerRef) ->
    receive
        {port_relationship_close, ReplyTo} ->
            true = erlang:port_close(Port),
            port_relationship_wait_down(Port, PortRef),
            ReplyTo ! {port_relationship_closed, self(), Port},
            port_relationship_closed_wait(Peer, PeerRef);
        {port_relationship_stop, ReplyTo} ->
            Peer ! stop,
            receive
                {'DOWN', PeerRef, process, Peer, normal} -> ok
            after 5000 ->
                erlang:error(port_relationship_peer_stop_timeout)
            end,
            ReplyTo ! {port_relationship_stopped, self(), Peer},
            ok
    end.

port_relationship_closed_wait(Peer, PeerRef) ->
    receive
        {port_relationship_stop, ReplyTo} ->
            Peer ! stop,
            receive
                {'DOWN', PeerRef, process, Peer, normal} -> ok
            after 5000 ->
                erlang:error(port_relationship_peer_stop_timeout)
            end,
            ReplyTo ! {port_relationship_stopped, self(), Peer},
            ok
    end.

port_relationship_wait_down(Port, PortRef) ->
    receive
        {'DOWN', PortRef, port, Port, _Reason} -> ok;
        {'EXIT', Port, _Reason} -> port_relationship_wait_down(Port, PortRef)
    after 5000 ->
        erlang:error(port_relationship_down_timeout)
    end.

port_relationship_close(ReplyTo, Target) ->
    Target ! {port_relationship_close, ReplyTo},
    ok.

port_relationship_stop(ReplyTo, Target) ->
    Target ! {port_relationship_stop, ReplyTo},
    ok.

%% Owning process-info workload. All relationships are created by these real
%% BEAM processes; the Rust driver supplies only placement, ordinary service,
%% phase bounds and terminal validation. Monitor references never leave the VM.
snapshot_target(Caller, Population) ->
    snapshot_target_start(Caller, Population, false).

%% The four F20 consumer rows use the same actual waiting target, but retain a
%% known non-tail call chain while it is parked. The scalar status row can
%% therefore prove that a request which asks for no frames does not need them.
snapshot_stack_target(Caller, Population) ->
    snapshot_target_start(Caller, Population, true).

snapshot_target_start(Caller, Population, CaptureStack) ->
    true = group_leader(self(), self()),
    put(snapshot_payload, {graph, [1,2,3,4,5,6,7,8]}),
    Target = self(),
    Pairs = snapshot_start_peers(Population, Target, []),
    Peers = [Pid || {Pid, _Ref} <- Pairs],
    snapshot_await_watching(Peers),
    lists:foreach(fun(Pid) -> true = erlang:suspend_process(Pid) end, Peers),
    %% This announces identities, not completed preparation. The owning driver
    %% must observe the original target Waiting, all relationships and exactly
    %% Population marker calls before it releases any query caller.
    Caller ! {snapshot_ready, Target, Peers},
    0 = process_flag(save_calls, Population),
    snapshot_fill_history(Peers),
    case CaptureStack of
        true -> snapshot_capture_1(Caller, Pairs);
        false -> snapshot_target_loop(Caller, Pairs)
    end.

snapshot_start_peers(0, _Target, Acc) -> lists:reverse(Acc);
snapshot_start_peers(Left, Target, Acc) ->
    Peer = spawn(?MODULE, snapshot_peer, [Target]),
    true = link(Peer),
    Ref = monitor(process, Peer),
    snapshot_start_peers(Left - 1, Target, [{Peer, Ref} | Acc]).

snapshot_peer(Target) ->
    Ref = monitor(process, Target),
    Target ! {snapshot_watching, self()},
    receive
        {snapshot_peer_stop, Target} ->
            true = demonitor(Ref, [flush]),
            ok
    end.

snapshot_await_watching([]) -> ok;
snapshot_await_watching(Peers) ->
    receive
        {snapshot_watching, Peer} ->
            true = lists:member(Peer, Peers),
            snapshot_await_watching(lists:delete(Peer, Peers))
    end.

snapshot_fill_history([]) -> ok;
snapshot_fill_history([_Peer | Rest]) ->
    ok = ?MODULE:snapshot_mark(ok),
    snapshot_fill_history(Rest).

snapshot_mark(Value) -> Value.

%% The result-dependent dictionary write prevents tail-call elimination. It runs
%% only after the controller releases the stopped target for teardown.
snapshot_capture_1(Caller, Pairs) ->
    Result = snapshot_capture_2(Caller, Pairs),
    put(snapshot_capture_unwind, 1),
    Result.

snapshot_capture_2(Caller, Pairs) ->
    Result = snapshot_capture_3(Caller, Pairs),
    put(snapshot_capture_unwind, 2),
    Result.

snapshot_capture_3(Caller, Pairs) ->
    Result = snapshot_capture_4(Caller, Pairs),
    put(snapshot_capture_unwind, 3),
    Result.

snapshot_capture_4(Caller, Pairs) ->
    Result = snapshot_capture_5(Caller, Pairs),
    put(snapshot_capture_unwind, 4),
    Result.

snapshot_capture_5(Caller, Pairs) ->
    Result = snapshot_capture_6(Caller, Pairs),
    put(snapshot_capture_unwind, 5),
    Result.

snapshot_capture_6(Caller, Pairs) ->
    Result = snapshot_capture_7(Caller, Pairs),
    put(snapshot_capture_unwind, 6),
    Result.

snapshot_capture_7(Caller, Pairs) ->
    Result = snapshot_target_loop(Caller, Pairs),
    put(snapshot_capture_unwind, 7),
    Result.

snapshot_target_loop(Caller, Pairs) ->
    receive
        {snapshot_stop, Caller} ->
            lists:foreach(fun({Peer, _Ref}) ->
                true = erlang:resume_process(Peer),
                Peer ! {snapshot_peer_stop, self()}
            end, Pairs),
            snapshot_await_peer_exits(Pairs),
            Caller ! {snapshot_stopped, self()},
            ok
    end.

snapshot_await_peer_exits([]) -> ok;
snapshot_await_peer_exits(Pairs) ->
    receive
        {'DOWN', Ref, process, Peer, normal} ->
            {value, {Peer, Ref}, Rest} = lists:keytake(Ref, 2, Pairs),
            snapshot_await_peer_exits(Rest)
    end.

snapshot_queries(ReadyTo, WorkDoneTo, Items, Total) ->
    receive
        {snapshot_ready, Target, Peers} ->
            ReadyTo ! {snapshot_queries_ready, self(), Target, Peers},
            receive snapshot_go -> ok end,
            Last = snapshot_query_loop(Target, Peers, Items, Total, undefined),
            WorkDoneTo ! {snapshot_work_done, self(), Target, Total},
            receive snapshot_finish -> ok end,
            Target ! {snapshot_stop, self()},
            receive {snapshot_stopped, Target} -> ok end,
            {snapshot_done, Target, Total, Peers, Last}
    end.

snapshot_query_loop(_Target, _Peers, _Items, 0, Last) -> Last;
snapshot_query_loop(Target, Peers, Items, Left, _Last) ->
    Result = case Items of
        default -> erlang:process_info(Target);
        _ -> erlang:process_info(Target, Items)
    end,
    true = snapshot_validate_result(Target, Peers, Items, Result),
    snapshot_query_loop(Target, Peers, Items, Left - 1, Result).

snapshot_validate_result(Target, Peers, default, Result) ->
    Keys = [current_function, initial_call, status, message_queue_len, links,
            dictionary, trap_exit, error_handler, priority, group_leader,
            total_heap_size, heap_size, stack_size, reductions,
            garbage_collection, suspending],
    Keys = [Key || {Key, _Value} <- Result],
    lists:foreach(fun({Key, Value}) ->
        true = snapshot_validate_value(Target, Peers, Key, Value)
    end, Result),
    true;
snapshot_validate_result(Target, Peers, Items, Result) when is_list(Items) ->
    Items = [Key || {Key, _Value} <- Result],
    lists:foreach(fun({Key, Value}) ->
        true = snapshot_validate_value(Target, Peers, Key, Value)
    end, Result),
    true;
snapshot_validate_result(Target, Peers, Item, {Item, Value}) ->
    snapshot_validate_value(Target, Peers, Item, Value).

snapshot_validate_value(_Target, _Peers, status, waiting) -> true;
snapshot_validate_value(_Target, _Peers, message_queue_len, 0) -> true;
snapshot_validate_value(_Target, Peers, links, Value) ->
    lists:sort(Peers) =:= lists:sort(Value);
snapshot_validate_value(_Target, Peers, monitors, Value) ->
    lists:sort([{process, Pid} || Pid <- Peers]) =:= lists:sort(Value);
snapshot_validate_value(_Target, Peers, monitored_by, Value) ->
    lists:sort(Peers) =:= lists:sort(Value);
snapshot_validate_value(_Target, Peers, suspending, Value) ->
    lists:sort([{Pid, 1, 0} || Pid <- Peers]) =:= lists:sort(Value);
snapshot_validate_value(_Target, [], last_calls, false) -> true;
snapshot_validate_value(_Target, Peers, last_calls, Value) ->
    lists:duplicate(length(Peers), {?MODULE, snapshot_mark, 1}) =:= Value;
snapshot_validate_value(_Target, _Peers, {dictionary, snapshot_payload}, Value) ->
    Value =:= {graph, [1,2,3,4,5,6,7,8]};
snapshot_validate_value(_Target, _Peers, dictionary, Value) ->
    Value =:= [{snapshot_payload, {graph, [1,2,3,4,5,6,7,8]}}];
snapshot_validate_value(_Target, _Peers, current_function, Value) ->
    Value =:= {?MODULE, snapshot_target_loop, 2};
snapshot_validate_value(_Target, _Peers, current_stacktrace, Value) ->
    snapshot_capture_stacktrace(Value);
snapshot_validate_value(_Target, _Peers, backtrace, Value) when is_binary(Value) ->
    snapshot_capture_backtrace(Value);
snapshot_validate_value(_Target, _Peers, initial_call, Value) ->
    Value =:= {?MODULE, snapshot_target, 2};
snapshot_validate_value(_Target, _Peers, trap_exit, false) -> true;
snapshot_validate_value(_Target, _Peers, error_handler, error_handler) -> true;
snapshot_validate_value(_Target, _Peers, priority, normal) -> true;
snapshot_validate_value(Target, _Peers, group_leader, Target) -> true;
snapshot_validate_value(_Target, _Peers, Key, Value)
        when Key =:= total_heap_size; Key =:= heap_size;
             Key =:= stack_size; Key =:= reductions ->
    is_integer(Value) andalso Value >= 0;
snapshot_validate_value(_Target, _Peers, garbage_collection, Value) ->
    %% Every returned GC property is inspected. Its physical limits/counters
    %% can change during the complete fixed workload, independently of policy.
    Keys = [max_heap_size, min_bin_vheap_size, min_heap_size,
            fullsweep_after, minor_gcs],
    Keys = [Key || {Key, _} <- Value],
    lists:foreach(fun
        ({max_heap_size, Limits}) ->
            #{size := Size, kill := Kill, error_logger := Log,
              include_shared_binaries := Shared} = Limits,
            4 = map_size(Limits),
            true = is_integer(Size) andalso Size >= 0,
            true = is_boolean(Kill), true = is_boolean(Log), true = is_boolean(Shared);
        ({_Key, Count}) -> true = is_integer(Count) andalso Count >= 0
    end, Value),
    true.

snapshot_capture_stacktrace([
    {?MODULE, snapshot_target_loop, TargetArity, _},
    {?MODULE, snapshot_capture_7, CaptureArity7, _},
    {?MODULE, snapshot_capture_6, CaptureArity6, _},
    {?MODULE, snapshot_capture_5, CaptureArity5, _},
    {?MODULE, snapshot_capture_4, CaptureArity4, _},
    {?MODULE, snapshot_capture_3, CaptureArity3, _},
    {?MODULE, snapshot_capture_2, CaptureArity2, _},
    {?MODULE, snapshot_capture_1, CaptureArity1, _}
]) ->
    snapshot_arity_is(TargetArity, 2) andalso
        snapshot_arity_is(CaptureArity1, 2) andalso
        snapshot_arity_is(CaptureArity2, 2) andalso
        snapshot_arity_is(CaptureArity3, 2) andalso
        snapshot_arity_is(CaptureArity4, 2) andalso
        snapshot_arity_is(CaptureArity5, 2) andalso
        snapshot_arity_is(CaptureArity6, 2) andalso
        snapshot_arity_is(CaptureArity7, 2);
snapshot_capture_stacktrace(_) -> false.

snapshot_arity_is(Value, Expected) when is_integer(Value) -> Value =:= Expected;
snapshot_arity_is(Args, Expected) when is_list(Args) -> length(Args) =:= Expected.

snapshot_capture_backtrace(Backtrace) ->
    lists:all(
        fun(Marker) -> binary:match(Backtrace, Marker) =/= nomatch end,
        [<<"process_info_selected_transport:snapshot_target_loop/2">>,
         <<"process_info_selected_transport:snapshot_capture_1/2">>,
         <<"process_info_selected_transport:snapshot_capture_2/2">>,
         <<"process_info_selected_transport:snapshot_capture_3/2">>,
         <<"process_info_selected_transport:snapshot_capture_4/2">>,
         <<"process_info_selected_transport:snapshot_capture_5/2">>,
         <<"process_info_selected_transport:snapshot_capture_6/2">>,
         <<"process_info_selected_transport:snapshot_capture_7/2">>]).

%% No-force foreign reads keep the caller's ordinary item receipt, including
%% duplicate atom keys and an empty item list. The child's own tally is not a
%% caller-cost oracle; the deterministic offline-home test checks its zero.
foreign_query_contract() ->
    Target = spawn(?MODULE, await_one, []),
    {[{reductions, R}, {reductions, R}], ItemCost} =
        probe_receipt(Target, [reductions, reductions]),
    {[], EmptyCost} = probe_receipt(Target, []),
    Target ! stop,
    {ItemCost, EmptyCost}.

probe_receipt(Target, Items) ->
    {reductions, Before} = erlang:process_info(self(), reductions),
    Result = erlang:process_info(Target, Items),
    {reductions, After} = erlang:process_info(self(), reductions),
    {Result, After - Before}.

%% A fresh child still owns a pending birth when its parent asks immediately.
%% The scheduler control checks this boundary before consuming the real fallback.
pending_initial_call_contract() ->
    Target = spawn(?MODULE, await_one, []),
    Result = erlang:process_info(Target, initial_call),
    Target ! stop,
    Result.
