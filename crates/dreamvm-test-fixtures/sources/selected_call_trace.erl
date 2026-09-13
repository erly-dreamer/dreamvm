%% Selected call-trace ordering fixture.
%%
%% Every patterned body sends its marker as its first observable action. The
%% tracer therefore proves that local, fun, higher-order, apply, external BEAM,
%% static BIF, and process-intercept entry routes all publish before the body.
-module(selected_call_trace).
-export([
    run/0,
    worker/1,
    local_call_target/1,
    local_tail_entry/1,
    local_tail_target/1,
    fun_target/1,
    higher_order_target/1,
    apply_entry/2,
    apply_target/1,
    tracer/1,
    install_one/0,
    owner_local_self/0
]).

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
            Tracer ! {body, higher_order_external}
    end.

tracer(Messages) ->
    receive
        {result, From, Worker} ->
            From ! classify(lists:reverse(Messages), Worker);
        Message ->
            tracer([Message | Messages])
    end.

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
    Parent = self(),
    Tracer = spawn(?MODULE, tracer, [[]]),
    install_patterns(),
    Worker = spawn(?MODULE, worker, [Tracer]),
    erlang:trace(Worker, true, [call, arity, {tracer, Tracer}]),
    Monitor = erlang:monitor(process, Worker),
    Worker ! go,
    receive
        {'DOWN', Monitor, process, Worker, _} -> ok
    end,
    Tracer ! {result, Parent, Worker},
    receive
        Result -> Result
    end.
