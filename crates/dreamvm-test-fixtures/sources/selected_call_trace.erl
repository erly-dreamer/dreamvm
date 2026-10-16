%% Selected call-trace ordering fixture.
%%
%% Every patterned body sends its marker as its first observable action. The
%% tracer therefore proves that local, fun, higher-order, apply, external BEAM,
%% static BIF, and process-intercept entry routes all publish before the body.
-module(selected_call_trace).
-compile({no_inline, [return_to_unmarked_leaf/0]}).
-export([
    run/0,
    running_termination/0,
    running_termination_worker/2,
    running_bif_origins/0,
    running_bif_worker/2,
    suffix_wrapper/0,
    suffix_wrapper_worker/1,
    reverse_wrapper/0,
    reverse_wrapper_worker/1,
    return_to/0,
    chronology/0,
    chronology_worker/1,
    chronology_target/0,
    apply_trace/0,
    apply_trace_worker/1,
    apply_trace_target/1,
    return_to_tail/0,
    return_to_tail_worker/1,
    return_to_external/0,
    return_to_worker/1,
    return_to_untraced/0,
    return_to_traced/0,
    return_to_leaf/1,
    source_match/0,
    source_worker/1,
    source_pair/4,
    source_tracer/1,
    metadata/0,
    metadata_worker/1,
    metadata_outer/0,
    metadata_caller/0,
    metadata_target/0,
    run_with/2,
    run_host/0,
    worker/1,
    worker_start/0,
    local_call_target/1,
    local_tail_entry/1,
    local_tail_target/1,
    fun_target/1,
    higher_order_target/1,
    apply_entry/2,
    apply_target/1,
    tracer/1,
    tracer_start/0,
    barrier_mailbox/0,
    barrier_exit/0,
    barrier_worker/1,
    barrier_worker_start/0,
    barrier_target/1,
    trace_delivered_order/0,
    trace_delivered_order/2,
    trace_delivered_order_host/0,
    trace_delivered_semantics/0,
    trace_delivered_live/0,
    trace_delivered_all/0,
    trace_delivered_former/1,
    trace_delivered_former_host/0,
    trace_delivered_pair/0,
    trace_delivered_then_exit/0,
    trace_delivered_invalid/0,
    trace_delivered_invalid_atom/0,
    trace_delivered_invalid_integer/0,
    install_one/0,
    owner_local_self/0
]).

barrier_mailbox() ->
    receive stop -> ok end.

barrier_exit() ->
    ok.

barrier_target(Tracer) ->
    Tracer ! barrier_body,
    ok.

barrier_worker(Tracer) ->
    receive
        go ->
            barrier_worker_go(
                erlang:whereis(selected_trace_delivered_parent),
                Tracer
            ),
            barrier_worker(Tracer);
        {go, Parent} ->
            barrier_worker_go(Parent, Tracer),
            barrier_worker(Tracer);
        stop ->
            ok
    end.

barrier_worker_go(Parent, Tracer) ->
    barrier_target(Tracer),
    Parent ! barrier_ready.

barrier_worker_start() ->
    barrier_worker(erlang:whereis(selected_trace_delivered_mailbox)).

trace_delivered_order() ->
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, barrier_worker, [Tracer]),
    trace_delivered_order(Worker, Tracer).

trace_delivered_order(Worker, Tracer) ->
    Parent = self(),
    trace_delivered_order(Worker, Tracer, {go, Parent}).

trace_delivered_order(Worker, Tracer, Go) ->
    Parent = self(),
    1 = erlang:trace_pattern(
        {?MODULE, barrier_target, 1},
        [{'_', [], []}],
        [local]
    ),
    1 = erlang:trace(Worker, true, [call, arity, send, {tracer, Tracer}]),
    Worker ! Go,
    receive barrier_ready -> ok end,
    Ref = erlang:trace_delivered(Worker),
    true = erts_internal:garbage_collect(major),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    classify_barrier(Messages, Worker, Parent, Tracer).

trace_delivered_order_host() ->
    trace_delivered_order(
        erlang:whereis(selected_trace_delivered_worker),
        erlang:whereis(selected_trace_delivered_mailbox),
        go
    ).

classify_barrier([
    {trace, Worker, call, {?MODULE, barrier_target, 1}},
    {trace, Worker, send, barrier_body, Tracer},
    barrier_body,
    {trace, Worker, send, barrier_ready, Parent}
], Worker, Parent, Tracer) ->
    trace_delivered_orders_current_call_send;
classify_barrier(_, _, _, _) ->
    wrong_trace_delivered_order.

trace_delivered_semantics() ->
    live = trace_delivered_live(),
    all = trace_delivered_all(),
    Former = spawn(?MODULE, barrier_exit, []),
    Monitor = erlang:monitor(process, Former),
    receive {'DOWN', Monitor, process, Former, _} -> ok end,
    former = trace_delivered_former(Former),
    invalid = trace_delivered_invalid(),
    trace_delivered_target_semantics.

trace_delivered_live() ->
    LiveRef = erlang:trace_delivered(self()),
    receive {trace_delivered, Self, LiveRef} when Self =:= self() -> ok end,
    live.

trace_delivered_all() ->
    AllRef = erlang:trace_delivered(all),
    receive {trace_delivered, all, AllRef} -> ok end,
    all.

trace_delivered_former(Former) ->
    FormerRef = erlang:trace_delivered(Former),
    receive {trace_delivered, Former, FormerRef} -> ok end,
    former.

trace_delivered_former_host() ->
    Former = erlang:whereis(selected_trace_delivered_former),
    Former ! stop,
    erlang:yield(),
    trace_delivered_former(Former).

trace_delivered_pair() ->
    Self = self(),
    First = erlang:trace_delivered(all),
    Second = erlang:trace_delivered(Self),
    receive
        {trace_delivered, ObservedTarget1, ObservedRef1} ->
            receive
                {trace_delivered, ObservedTarget2, ObservedRef2} ->
                    case {
                        ObservedTarget1,
                        ObservedRef1,
                        ObservedTarget2,
                        ObservedRef2
                    } of
                        {all, First, Self, Second} -> trace_delivered_pair_association;
                        {Self, Second, all, First} -> trace_delivered_pair_association;
                        _ -> wrong_trace_delivered_pair_association
                    end
            end
    end.

trace_delivered_then_exit() ->
    erlang:trace_delivered(all),
    caller_exited.

trace_delivered_invalid() ->
    ok = trace_delivered_badarg(catch erlang:trace_delivered(not_all)),
    ok = trace_delivered_badarg(catch erlang:trace_delivered(42)),
    invalid.

trace_delivered_invalid_atom() ->
    erlang:trace_delivered(not_all).

trace_delivered_invalid_integer() ->
    erlang:trace_delivered(42).

trace_delivered_badarg({'EXIT', {badarg, _}}) -> ok;
trace_delivered_badarg({'EXIT', badarg}) -> ok.

local_call_target(Tracer) ->
    Tracer ! {body, local_call},
    ok.

local_tail_entry(Tracer) ->
    local_tail_target(Tracer).

local_tail_target(Tracer) ->
    Tracer ! {body, local_tail},
    ok.

fun_target(Tracer) ->
    Tracer ! {body, local_fun},
    ok.

higher_order_target(Tracer) ->
    Tracer ! {body, higher_order_fun},
    ok.

apply_entry(Module, Tracer) ->
    apply(Module, apply_target, [Tracer]).

apply_target(Tracer) ->
    Tracer ! {body, apply_last},
    ok.

worker(Tracer) ->
    receive
        go ->
            worker_go(erlang:whereis(selected_call_trace_parent), Tracer);
        {go, Parent} ->
            worker_go(Parent, Tracer)
    end.

worker_go(Parent, Tracer) ->
    local_call_target(Tracer),
    local_tail_entry(Tracer),
    LocalFun = fun fun_target/1,
    LocalFun(Tracer),
    lists:foreach(fun higher_order_target/1, [Tracer]),
    apply_entry(?MODULE, Tracer),
    selected_call_trace_peer:external_target(Tracer),
    lists:reverse([b, a]),
    Tracer ! {body, lists_reverse},
    erlang:put(selected_call_trace_key, selected_call_trace_value),
    Tracer ! {body, erlang_put},
    erlang:process_info(self()),
    Tracer ! {body, process_info},
    ExternalFun = fun lists:reverse/1,
    lists:foreach(ExternalFun, [[b, a]]),
    Tracer ! {body, higher_order_external},
    Parent ! {worker_done, self()}.

worker_start() ->
    worker(erlang:whereis(selected_call_trace_tracer)).

tracer(Messages) ->
    receive
        {result, From, Worker} ->
            From ! classify(lists:reverse(Messages), Worker);
        stop ->
            ok;
        Message ->
            tracer([Message | Messages])
    end.

tracer_start() ->
    tracer([]).

classify([
    {trace, Worker, call, {?MODULE, local_call_target, 1}},
    {body, local_call},
    {trace, Worker, call, {?MODULE, local_tail_target, 1}},
    {body, local_tail},
    {trace, Worker, call, {?MODULE, fun_target, 1}},
    {body, local_fun},
    {trace, Worker, call, {?MODULE, higher_order_target, 1}},
    {body, higher_order_fun},
    {trace, Worker, call, {?MODULE, apply_target, 1}},
    {body, apply_last},
    {trace, Worker, call, {selected_call_trace_peer, external_target, 1}},
    {body, external_beam},
    {trace, Worker, call, {lists, reverse, 1}},
    {body, lists_reverse},
    {trace, Worker, call, {erlang, put, 2}},
    {body, erlang_put},
    {trace, Worker, call, {erlang, process_info, 1}},
    {body, process_info},
    {trace, Worker, call, {lists, reverse, 1}},
    {body, higher_order_external}
], Worker) ->
    all_call_entries_before_body;
classify(_, _) ->
    wrong_order.

install_patterns() ->
    Targets = [
        {?MODULE, local_call_target, 1},
        {?MODULE, local_tail_target, 1},
        {?MODULE, fun_target, 1},
        {?MODULE, higher_order_target, 1},
        {?MODULE, apply_target, 1},
        {selected_call_trace_peer, external_target, 1},
        {lists, reverse, 1},
        {erlang, put, 2},
        {erlang, process_info, 1}
    ],
    [1 = erlang:trace_pattern(Target, [{'_', [], []}], [local]) || Target <- Targets],
    ok.

install_one() ->
    erts_internal:garbage_collect(major),
    erlang:trace_pattern(
        {?MODULE, local_call_target, 1},
        [{'_', [], []}],
        [local]
    ).

owner_local_self() ->
    self() ! selected_call_trace_self_marker,
    receive selected_call_trace_self_marker -> ok end,
    owner_local_self_round_trip.

run() ->
    Tracer = spawn(?MODULE, tracer, [[]]),
    Worker = spawn(?MODULE, worker, [Tracer]),
    run_with(Tracer, Worker).

run_with(Tracer, Worker) ->
    Parent = self(),
    run_with(Tracer, Worker, {go, Parent}).

run_with(Tracer, Worker, Go) ->
    Parent = self(),
    install_patterns(),
    erlang:trace(Worker, true, [call, arity, {tracer, Tracer}]),
    Worker ! Go,
    receive
        {worker_done, Worker} -> ok
    end,
    Tracer ! {result, Parent, Worker},
    receive
        Result ->
            Tracer ! stop,
            Result
    end.

run_host() ->
    run_with(
        erlang:whereis(selected_call_trace_tracer),
        erlang:whereis(selected_call_trace_worker),
        go
    ).

%% One source-boundary case combines container description, qualified literal
%% equality, and repeated variables over independently built nested values.
source_match() ->
    Parent = self(),
    Tracer = spawn(?MODULE, source_tracer, [[]]),
    Worker = spawn(?MODULE, source_worker, [Tracer]),
    Match = [
        {['_', '_',
          {source_value, 16#100000000000000000000,
           #{items => '$1', bits => '$2'}},
          {source_value, 16#100000000000000000000,
           #{items => '$1', bits => '$2'}}], [], []},
        {['_', numeric_mismatch,
          {source_value, 16#100000000000000000000, '$1'},
          {source_value, 16#100000000000000000000, '$1'}], [], []},
        {['_', equal_float,
          {source_value, 16#100000000000000000000, '$1'},
          {source_value, 16#100000000000000000000, '$1'}], [], []}
    ],
    1 = erlang:trace_pattern({?MODULE, source_pair, 4}, Match, [local]),
    1 = erlang:trace(Worker, true, [call, {tracer, Tracer}]),
    Worker ! {source_go, Parent},
    receive {source_done, Worker} -> ok end,
    Tracer ! {source_result, Parent, Worker},
    receive Result -> Result end.

source_worker(Tracer) ->
    receive
        {source_go, Parent} ->
            Literal = 16#100000000000000000000,
            Left = source_nested_value(),
            Right = source_nested_value(),
            source_pair(Tracer, equal_graph,
                {source_value, Literal, Left},
                {source_value, Literal, Right}),
            source_pair(Tracer, numeric_mismatch,
                {source_value, Literal, 5},
                {source_value, Literal, 5.0}),
            source_pair(Tracer, equal_float,
                {source_value, Literal, 5.0},
                {source_value, Literal, 5.0}),
            source_pair(Tracer, literal_mismatch,
                {source_value, 16#100000000000000000001, Left},
                {source_value, Literal, Right}),
            Parent ! {source_done, self()}
    end.

source_nested_value() ->
    #{items => source_list(20), bits => <<42:6, 3:70>>}.

source_list(0) -> [];
source_list(N) -> [N | source_list(N - 1)].

source_pair(Tracer, Tag, _Left, _Right) ->
    Tracer ! {source_body, Tag},
    ok.

source_tracer(Messages) ->
    receive
        {source_result, Parent, Worker} ->
            Parent ! classify_source(lists:reverse(Messages), Worker);
        Message ->
            source_tracer([Message | Messages])
    end.

classify_source([
    {trace, Worker, call, {?MODULE, source_pair, [Tracer, equal_graph,
        {source_value, 16#100000000000000000000, Left},
        {source_value, 16#100000000000000000000, Right}]}},
    {source_body, equal_graph},
    {source_body, numeric_mismatch},
    {trace, Worker, call, {?MODULE, source_pair, [Tracer, equal_float,
        {source_value, 16#100000000000000000000, 5.0},
        {source_value, 16#100000000000000000000, 5.0}]}},
    {source_body, equal_float},
    {source_body, literal_mismatch}
], Worker) when Left =:= Right ->
    selected_call_source_matches_before_body;
classify_source(_, _) ->
    wrong_selected_call_source.

%% The compiled pattern retains its depth after the VM default changes.
metadata() ->
    Parent = self(),
    Worker = spawn(?MODULE, metadata_worker, [Parent]),
    Previous = erlang:system_flag(backtrace_depth, 2),
    Match = [{'_', [], [{message, {{{caller_line}, {current_stacktrace},
        {current_stacktrace, 64}, {current_stacktrace, 0}}}}]}],
    try
        1 = erlang:trace_pattern({?MODULE, metadata_target, 0}, Match, [local])
    after
        erlang:system_flag(backtrace_depth, Previous)
    end,
    1 = erlang:trace(Worker, true, [call, {tracer, Parent}]),
    Worker ! metadata_go,
    Result = receive
        {trace, Worker, call, {?MODULE, metadata_target, []}, Metadata} ->
            classify_metadata(Metadata)
    end,
    receive {metadata_done, Worker} -> ok end,
    1 = erlang:trace_pattern({?MODULE, metadata_target, 0}, false, [local]),
    Result.

metadata_worker(Parent) ->
    receive metadata_go -> ok end,
    metadata_outer(),
    Parent ! {metadata_done, self()}.

metadata_outer() ->
    metadata_caller(),
    put(metadata_outer, done).

metadata_caller() ->
    metadata_target(),
    put(metadata_caller, done).

metadata_target() ->
    get(metadata_target).

classify_metadata({
    {?MODULE, metadata_caller, 0, {File, Line}},
    [{?MODULE, metadata_caller, 0, CallerLocation},
     {?MODULE, metadata_outer, 0, OuterLocation}] = Stack,
    Stack,
    []
}) when is_list(File), is_integer(Line), Line > 0,
        is_list(CallerLocation), is_list(OuterLocation) ->
    selected_call_metadata;
classify_metadata(Other) ->
    {wrong_selected_call_metadata, Other}.

%% OTP arms return_to at a fired local callee breakpoint, not at its caller.
%% Keep both callers non-tail so each native continuation has a real MFA.
return_to() ->
    Parent = self(),
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, return_to_worker, [Parent]),
    [1 = erlang:trace_pattern(MFA, true, [local]) || MFA <- [
        {?MODULE, return_to_leaf, 1},
        {?MODULE, return_to_traced, 0},
        {lists, reverse, 1},
        {erlang, process_info, 1}
    ]],
    1 = erlang:trace(Worker, true, [call, arity, return_to, {tracer, Tracer}]),
    Worker ! go,
    receive {Worker, done} -> ok end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    Leaf = {?MODULE, return_to_leaf, 1},
    Reverse = {lists, reverse, 1},
    Info = {erlang, process_info, 1},
    Untraced = {?MODULE, return_to_untraced, 0},
    Traced = {?MODULE, return_to_traced, 0},
    WorkerMFA = {?MODULE, return_to_worker, 1},
    [
        {trace, Worker, call, Leaf},
        {trace, Worker, return_to, Untraced},
        {trace, Worker, call, Reverse},
        {trace, Worker, return_to, Untraced},
        {trace, Worker, call, Info},
        {trace, Worker, return_to, Untraced},
        {trace, Worker, call, Traced},
        {trace, Worker, call, Leaf},
        {trace, Worker, return_to, Traced},
        {trace, Worker, call, Reverse},
        {trace, Worker, return_to, Traced},
        {trace, Worker, call, Info},
        {trace, Worker, return_to, Traced},
        {trace, Worker, return_to, WorkerMFA}
    ] = Messages,
    Worker ! stop,
    Tracer ! stop,
    selected_native_return_to_order.

return_to_worker(Parent) ->
    receive go -> ok end,
    {leaf, [a, b], [_ | _]} = return_to_untraced(),
    {leaf, [a, b], [_ | _], untraced_leaf} = return_to_traced(),
    Parent ! {self(), done},
    receive stop -> ok end.

return_to_untraced() ->
    A = return_to_leaf(leaf),
    B = lists:reverse([b, a]),
    C = erlang:process_info(self()),
    {A, B, C}.

return_to_traced() ->
    A = return_to_leaf(leaf),
    B = lists:reverse([b, a]),
    C = erlang:process_info(self()),
    D = return_to_unmarked_leaf(),
    {A, B, C, D}.

return_to_leaf(Value) -> Value.

return_to_unmarked_leaf() -> untraced_leaf.

%% An explicit remote call uses the ordinary export continuation even though
%% the target belongs to this module. Its traced native tail shares that CP.
return_to_tail() ->
    Parent = self(),
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, return_to_tail_worker, [Parent]),
    1 = erlang:trace_pattern({?MODULE, return_to_external, 0}, true, [local]),
    1 = erlang:trace_pattern({lists, reverse, 1}, true, [local]),
    1 = erlang:trace(Worker, true, [call, arity, return_to, {tracer, Tracer}]),
    Worker ! go,
    receive {Worker, done} -> ok end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    [
        {trace, Worker, call, {?MODULE, return_to_external, 0}},
        {trace, Worker, call, {lists, reverse, 1}},
        {trace, Worker, return_to, {?MODULE, return_to_tail_worker, 1}}
    ] = Messages,
    Worker ! stop,
    Tracer ! stop,
    selected_tail_return_to_once.

return_to_tail_worker(Parent) ->
    receive go -> ok end,
    [a, b] = ?MODULE:return_to_external(),
    Parent ! {self(), done},
    receive stop -> ok end.

return_to_external() -> lists:reverse([b, a]).

%% OTP lowers direct apply/2,3 calls to apply instructions. Only the actual
%% callback entry is traced, including replay of its nonempty match program.
apply_trace() ->
    Parent = self(),
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, apply_trace_worker, [Parent]),
    1 = erlang:trace_pattern({erlang, apply, 2}, true, [local]),
    1 = erlang:trace_pattern({erlang, apply, 3}, true, [local]),
    1 = erlang:trace_pattern(
        {?MODULE, apply_trace_target, 1},
        [{'_', [], [{message, callback}]}],
        [local]
    ),
    1 = erlang:trace(Worker, true, [call, arity, return_to, {tracer, Tracer}]),
    Worker ! go,
    receive {Worker, done} -> ok end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    [
        {trace, Worker, call, {?MODULE, apply_trace_target, 1}, callback},
        {trace, Worker, return_to, {?MODULE, apply_trace_invoke2, 2}},
        {trace, Worker, call, {?MODULE, apply_trace_target, 1}, callback},
        {trace, Worker, return_to, {?MODULE, apply_trace_invoke3, 3}},
        {trace, Worker, call, {?MODULE, apply_trace_target, 1}, callback},
        {trace, Worker, return_to, {?MODULE, apply_trace_worker, 1}},
        {trace, Worker, call, {?MODULE, apply_trace_target, 1}, callback},
        {trace, Worker, return_to, {?MODULE, apply_trace_worker, 1}}
    ] = Messages,
    Worker ! stop,
    Tracer ! stop,
    selected_apply_target_once.

apply_trace_worker(Parent) ->
    receive go -> ok end,
    {returned, first} = apply_trace_invoke2(fun apply_trace_target/1, [first]),
    {returned, second} = apply_trace_invoke3(?MODULE, apply_trace_target, [second]),
    third = apply_trace_tail2(fun apply_trace_target/1, [third]),
    fourth = apply_trace_tail3(?MODULE, apply_trace_target, [fourth]),
    fourth = erlang:get(apply_trace_body),
    Parent ! {self(), done},
    receive stop -> ok end.

apply_trace_invoke2(Fun, Args) ->
    Result = erlang:apply(Fun, Args),
    {returned, Result}.

apply_trace_invoke3(Module, Function, Args) ->
    Result = erlang:apply(Module, Function, Args),
    {returned, Result}.

apply_trace_target(first) ->
    undefined = erlang:put(apply_trace_body, first),
    first;
apply_trace_target(second) ->
    first = erlang:put(apply_trace_body, second),
    second;
apply_trace_target(third) ->
    second = erlang:put(apply_trace_body, third),
    third;
apply_trace_target(fourth) ->
    third = erlang:put(apply_trace_body, fourth),
    fourth.

apply_trace_tail2(Fun, Args) -> erlang:apply(Fun, Args).
apply_trace_tail3(Module, Function, Args) -> erlang:apply(Module, Function, Args).

%% Strict timestamp pairs must increase in the actual tracer mailbox order.
%% The real nonempty match program crosses the selected trace service, while
%% running edges exercise its existing scheduler continuation boundaries.
chronology() ->
    Parent = self(),
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, chronology_worker, [Parent]),
    1 = erlang:trace_pattern(
        {?MODULE, chronology_target, 0},
        [{'_', [], [{return_trace}]}],
        [local]
    ),
    1 = erlang:trace(Worker, true, [
        call, arity, return_to, running, strict_monotonic_timestamp,
        {tracer, Tracer}
    ]),
    Worker ! go,
    receive {Worker, done} -> ok end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    [
        {trace_ts, Worker, call, {?MODULE, chronology_target, 0}, CallTs},
        {trace_ts, Worker, return_from, {?MODULE, chronology_target, 0}, ok, FromTs},
        {trace_ts, Worker, return_to, {?MODULE, chronology_worker, 1}, ToTs}
    ] = [Event || Event <- Messages,
                  lists:member(element(3, Event), [call, return_from, return_to])],
    case CallTs < FromTs andalso FromTs < ToTs of
        true -> ok;
        false -> error({terminal_trace_timestamp_order, CallTs, FromTs, ToTs})
    end,
    [First | Rest] = Messages,
    lists:foldl(fun(Event, Previous) ->
        Timestamp = element(tuple_size(Event), Event),
        case Previous < Timestamp of
            true -> Timestamp;
            false -> error({trace_timestamp_order, Previous, Timestamp, Event})
        end
    end, element(tuple_size(First), First), Rest),
    Worker ! stop,
    Tracer ! stop,
    selected_trace_timestamp_order.

chronology_worker(Parent) ->
    receive go -> ok end,
    ok = chronology_target(),
    Parent ! {self(), done},
    receive stop -> ok end.

chronology_target() ->
    undefined = erlang:put(chronology_body, once),
    ok.

%% The Erlang reverse/1 wrapper calls the native reverse/2 for a long list.
%% Its nested call remains visible even when both entries use local tracing.
reverse_wrapper() ->
    Parent = self(),
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, reverse_wrapper_worker, [Parent]),
    1 = erlang:trace_pattern({lists, reverse, 1}, true, [local]),
    1 = erlang:trace_pattern({lists, reverse, 2}, true, [local]),
    1 = erlang:trace(Worker, true, [call, arity, return_to, {tracer, Tracer}]),
    Worker ! go,
    receive {Worker, reversed_once} -> ok end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    [
        {trace, Worker, call, {lists, reverse, 1}},
        {trace, Worker, call, {lists, reverse, 2}},
        {trace, Worker, return_to, {lists, reverse, 1}},
        {trace, Worker, return_to, {?MODULE, reverse_wrapper_worker, 1}}
    ] = Messages,
    Worker ! stop,
    Tracer ! stop,
    selected_reverse_wrapper_trace.

reverse_wrapper_worker(Parent) ->
    receive go -> ok end,
    undefined = put(reverse_wrapper_body, once),
    [d, c, b, a] = lists:reverse([a, b, c, d]),
    once = get(reverse_wrapper_body),
    Parent ! {self(), reversed_once},
    receive stop -> ok end.

%% The real suffix/2 wrapper selects the tail through lists:nthtail/2.
suffix_wrapper() ->
    Parent = self(),
    Tracer = spawn(?MODULE, barrier_mailbox, []),
    Worker = spawn(?MODULE, suffix_wrapper_worker, [Parent]),
    1 = erlang:trace_pattern({lists, suffix, 2}, true, [local]),
    1 = erlang:trace_pattern({lists, nthtail, 2}, true, [local]),
    1 = erlang:trace(Worker, true, [call, arity, return_to, {tracer, Tracer}]),
    Worker ! go,
    receive {Worker, suffix_once} -> ok end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok end,
    {messages, Messages} = erlang:process_info(Tracer, messages),
    [
        {trace, Worker, call, {lists, suffix, 2}},
        {trace, Worker, call, {lists, nthtail, 2}},
        {trace, Worker, return_to, {lists, suffix, 2}},
        {trace, Worker, return_to, {?MODULE, suffix_wrapper_worker, 1}}
    ] = Messages,
    Worker ! stop,
    Tracer ! stop,
    selected_suffix_wrapper_trace.

suffix_wrapper_worker(Parent) ->
    receive go -> ok end,
    undefined = put(suffix_wrapper_body, once),
    true = lists:suffix([c, d], [a, b, c, d]),
    once = get(suffix_wrapper_body),
    Parent ! {self(), suffix_once},
    receive stop -> ok end.


%% Trace an already waiting worker so setup precedes its observed scheduling
%% stream. Monitor completion
%% and trace_delivered fence the original tracer mailbox before inspection.
running_termination() ->
    lists:foreach(fun(Mode) ->
        Tracer = spawn(?MODULE, barrier_mailbox, []),
        Worker = spawn(?MODULE, running_termination_worker, [self(), Mode]),
        Mon = erlang:monitor(process, Worker),
        receive {Worker, ready} -> ok end,
        running_termination_waiting(Worker),
        1 = erlang:trace(Worker, true, [running, {tracer, Tracer}]),
        Worker ! go,
        receive {Worker, body, Mode} -> ok end,
        receive
            {'DOWN', Mon, process, Worker, normal} when Mode =:= normal -> ok;
            {'DOWN', Mon, process, Worker, {running_terminal_failure, Stack}}
                when Mode =:= uncaught, is_list(Stack) -> ok
        end,
        Ref = erlang:trace_delivered(Worker),
        receive {trace_delivered, Worker, Ref} -> ok end,
        {messages, Messages} = erlang:process_info(Tracer, messages),
        running_termination_events(Worker, Messages),
        Tracer ! stop
    end, [normal, uncaught]),
    selected_running_termination_order.

%% Intermediate real scheduling episodes need not have the same count on
%% both VMs. Every complete tuple must still alternate IN,(OUT,IN)*, leaving
%% the terminal IN unmatched. No event or MFA is filtered from this check.
running_termination_events(Worker, Messages) ->
    In = {trace, Worker, in, {?MODULE, running_termination_worker, 2}},
    Out = {trace, Worker, out, {?MODULE, running_termination_worker, 2}},
    [In | Rest] = Messages,
    running_termination_pairs(Rest, In, Out).

running_termination_pairs([], _In, _Out) -> ok;
running_termination_pairs([Out, In | Rest], In, Out) ->
    running_termination_pairs(Rest, In, Out).

running_termination_waiting(Worker) ->
    case erlang:process_info(Worker, status) of
        {status, waiting} -> ok;
        _ -> erlang:yield(), running_termination_waiting(Worker)
    end.

running_termination_worker(Parent, Mode) ->
    Parent ! {self(), ready},
    receive go -> ok end,
    undefined = erlang:put(running_terminal_body, Mode),
    Parent ! {self(), body, Mode},
    case Mode of
        normal -> ok;
        uncaught -> erlang:error(running_terminal_failure)
    end.

%% Build before tracing so the observed work is the original selected BIF.
%% Scheduling counts may vary, but a suspended ordinary BIF must own its MFA;
%% inline length keeps the actual caller instead.
running_bif_origins() ->
    lists:foreach(fun(Mode) ->
        Tracer = spawn(?MODULE, barrier_mailbox, []),
        Worker = spawn(?MODULE, running_bif_worker, [self(), Mode]),
        receive {Worker, ready} -> ok end,
        running_termination_waiting(Worker),
        1 = erlang:trace(Worker, true, [running, {tracer, Tracer}]),
        Worker ! {go, length},
        receive {Worker, done} -> ok end,
        running_termination_waiting(Worker),
        1 = erlang:trace(Worker, false, [running]),
        Ref = erlang:trace_delivered(Worker),
        receive {trace_delivered, Worker, Ref} -> ok end,
        {messages, Messages} = erlang:process_info(Tracer, messages),
        Caller = {?MODULE, running_bif_worker, 2},
        Bif = case Mode of
            member -> {lists, member, 2};
            reverse -> {lists, reverse, 2};
            dynamic_length -> {erlang, length, 3};
            dynamic_length_error -> {erlang, length, 3};
            dynamic_length_short -> Caller;
            length -> Caller
        end,
        Valid = lists:all(fun({trace, P, Edge, MFA}) ->
            P =:= Worker andalso (Edge =:= in orelse Edge =:= out)
                andalso (MFA =:= Caller orelse MFA =:= Bif)
        end, Messages),
        case Valid of
            true -> ok;
            false -> erlang:error({unexpected_running_bif_frames, Mode, Messages})
        end,
        true = lists:any(fun({trace, _, out, MFA}) -> MFA =:= Bif;
                            (_) -> false end, Messages),
        true = lists:any(fun({trace, _, in, MFA}) -> MFA =:= Bif;
                            (_) -> false end, Messages),
        Worker ! stop,
        Tracer ! stop
    end, [member, reverse, length, dynamic_length, dynamic_length_error,
          dynamic_length_short]),
    selected_running_bif_origins.

running_bif_worker(Parent, Mode) ->
    Proper = case Mode of
        dynamic_length_short -> [one];
        _ -> lists:seq(1, 3000000)
    end,
    List = case Mode of
        dynamic_length_error -> lists:reverse(Proper, invalid_tail);
        _ -> Proper
    end,
    Parent ! {self(), ready},
    DynamicFunction = receive {go, Function} -> Function end,
    case Mode of
        member -> false = lists:member(absent, List);
        reverse -> [3000000 | _] = lists:reverse(List, []);
        length -> 3000000 = length(List);
        dynamic_length -> 3000000 = erlang:apply(erlang, DynamicFunction, [List]);
        dynamic_length_short -> 1 = erlang:apply(erlang, DynamicFunction, [List]);
        dynamic_length_error ->
            try erlang:apply(erlang, DynamicFunction, [List]) of
                _ -> erlang:error(expected_length_badarg)
            catch
                error:badarg:Stack ->
                    [{erlang, length, [List], _} | _] = Stack,
                    ok
            end
    end,
    Parent ! {self(), done},
    receive stop -> ok end.
