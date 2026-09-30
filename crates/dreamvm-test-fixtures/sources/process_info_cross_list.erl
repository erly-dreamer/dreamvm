%% process_info_cross_list: cross-process `process_info(Pid, [Key, ...])` LIST
%% form oracle (ADR 0016).
%%
%% The SINGLE-key cross-process form (`process_info(B, current_stacktrace)`) is
%% routed through the owner-routed introspection protocol and covered by
%% `process_info_cross_stacktrace`. The LIST form
%% (`process_info(B, [current_stacktrace, dictionary, ...])`) was NOT routed
%% through that substrate -- it fell to the layer-6 BIF stub, which returns an
%% EMPTY `current_stacktrace` and EMPTY `dictionary` for a non-self target (the
%% values live in B's layer-7 ProcessImpl). `test_server:get_loc/1` (every
%% common_test timetrap) reads `process_info(Pid, [current_stacktrace, ...])` on
%% a timed-out process via this exact list form, so the empty stacktrace leaked
%% the wrong CT timetrap reason term.
%%
%% Process A spawns worker B, which descends through a known NON-TAIL call chain
%% (worker_loop/1 -> deeper/1 -> innermost/1), seeds its dictionary, and parks in
%% a `receive`. A then calls the LIST form requesting a MIX of snapshot keys
%% (current_stacktrace, dictionary -- layer-7) and layer-6 keys (messages,
%% registered_name, status). The list form must return the SAME `{Key, Value}`
%% pairs, in the SAME order, as N single-key calls would -- with ALWAYS_WRAP
%% (every entry wrapped, so `{registered_name, []}` appears even though the
%% single-key form returns a bare `[]`).
%%
%% OTP 29.0.1, run live, returns for B parked in the innermost receive:
%%
%%   [{current_stacktrace,
%%     [{process_info_cross_list, innermost,   1, [{file,_},{line,_}]},
%%      {process_info_cross_list, deeper,      1, [{file,_},{line,_}]},
%%      {process_info_cross_list, worker_loop, 1, [{file,_},{line,_}]}]},
%%    {dictionary, [{marker, found}]},
%%    {messages, []},
%%    {registered_name, []},
%%    {status, waiting}]
%%
%% The MFA chain and dictionary contents are the compatibility assertions; the
%% per-frame `[{file,_},{line,_}]` location is layout-dependent (DREAM emits
%% `[]`, a documented additive structural difference).
%%
%% `run/0` returns `{ok, B, ListResult}` so the scheduler-driven test can pin the
%% reply structurally (B's pid by position, the per-key pairs + their order).
-module(process_info_cross_list).
-export([run/0, worker_loop/1, allocator_capability/0,
         allocator_capability_contract/0, allocator_async_contract/0,
         system_flag_linkage/0]).

worker_loop(Parent) ->
    R = deeper(Parent),
    {worker_done, R}.

deeper(Parent) ->
    R = innermost(Parent),
    {deeper_done, R}.

innermost(Parent) ->
    put(marker, found),
    Parent ! {ready, self()},
    receive
        stop -> innermost_result
    end.

run() ->
    Parent = self(),
    B = spawn(?MODULE, worker_loop, [Parent]),
    %% Synchronise: B signals readiness once it is parked in the innermost
    %% receive with its dictionary seeded. After this, B's stack is the known
    %% three-frame chain and its dictionary holds `{marker, found}`.
    receive
        {ready, B} -> ok
    end,
    Result = process_info(B, [current_stacktrace, dictionary, messages,
                              registered_name, status]),
    B ! stop,
    {ok, B, Result}.

%% Run the OTP oracle with required allocators disabled (+Mea min).
%% Capability failure precedes memory category and element validation.
allocator_capability() ->
    Memory = [memory_all_result(), memory_result(total),
              memory_result(unknown_category), memory_result([]),
              memory_result([total, total]), memory_result([17]),
              memory_result([total | bad]), memory_result(17)],
    Allocator = [allocator_result({allocator, eheap_alloc}),
                 allocator_result({allocator_sizes, eheap_alloc}),
                 allocator_result({allocator, [eheap_alloc]}),
                 allocator_result({allocator, []}),
                 allocator_result({allocator, [eheap_alloc, eheap_alloc]}),
                 allocator_result({allocator, [eheap_alloc | bad]}),
                 allocator_result({allocator, unknown_allocator}),
                 allocator_result({allocator, 17}),
                 allocator_result({allocator_sizes, sys_alloc})],
    {Memory, Allocator}.

allocator_capability_contract() ->
    allocator_capability() =:=
        {[{error, notsup}, {error, notsup}, {error, notsup},
          {error, notsup}, {error, notsup}, {error, notsup},
          {error, notsup}, {error, badarg}],
         [{ok, false}, {ok, false}, {ok, [{eheap_alloc, false}]},
          {error, badarg}, {error, badarg}, {error, badarg},
          {error, badarg}, {error, function_clause},
          {ok, [{instance, 0, []}]}]}.

memory_all_result() ->
    try erlang:memory() of Value -> {ok, Value}
    catch error:Reason -> {error, Reason}
    end.

memory_result(Argument) ->
    try erlang:memory(Argument) of Value -> {ok, Value}
    catch error:Reason -> {error, Reason}
    end.

allocator_result(Argument) ->
    try erlang:system_info(Argument) of Value -> {ok, Value}
    catch error:Reason -> {error, Reason}
    end.

%% One response comes from each normal scheduler, including offline homes.
%% The disabled capability oracle uses +Mea min, as above.
allocator_async_contract() ->
    Count = erlang:system_info(schedulers),
    Aux = erts_internal:no_aux_work_threads(),
    Results = [allocator_async_reply(allocator_sizes, Count),
               allocator_async_reply(memory_internal, Count)],
    BadRef = allocator_result({allocator_sizes, 17, [eheap_alloc]}),
    Ref = make_ref(),
    Empty = allocator_result({allocator_sizes, Ref, []}),
    Duplicate = allocator_result({allocator_sizes, Ref, [eheap_alloc, eheap_alloc]}),
    Improper = allocator_result({allocator_sizes, Ref, [eheap_alloc | bad]}),
    Unknown = allocator_result({allocator_sizes, Ref, [unknown_allocator]}),
    Aux =:= Count + 1 andalso Results =:= [true, true] andalso
        [BadRef, Empty, Duplicate, Improper, Unknown] =:=
        lists:duplicate(5, {error, badarg}).

allocator_async_reply(Kind, Count) ->
    Ref = make_ref(),
    true = erlang:system_info({Kind, Ref, [eheap_alloc, sys_alloc]}),
    Replies = allocator_collect(Ref, Count, []),
    Homes = lists:sort([Home || {Home, _} <- Replies]),
    Rows = lists:sort(lists:append([Items || {_, Items} <- Replies])),
    Homes =:= lists:seq(1, Count) andalso
        Rows =:= lists:sort([{eheap_alloc, false}, {sys_alloc, 0, []}]).

allocator_collect(_Ref, 0, Acc) -> Acc;
allocator_collect(Ref, Count, Acc) ->
    receive
        {Ref, Home, Rows} -> allocator_collect(Ref, Count - 1, [{Home, Rows} | Acc])
    after 5000 -> error(allocator_reply_timeout)
    end.

%% Read each configured value through the ordinary selected system-info call.
%% Restore both VM-wide settings even if a getter or setter fails.
system_flag_linkage() ->
    Limit = erlang:system_info(outstanding_system_requests_limit),
    Logger = erlang:system_info(system_logger),
    Me = self(),
    try
        Limit = erlang:system_flag(outstanding_system_requests_limit, 97),
        97 = erlang:system_info(outstanding_system_requests_limit),
        97 = erlang:system_flag(outstanding_system_requests_limit, 101),
        101 = erlang:system_info(outstanding_system_requests_limit),
        Logger = erlang:system_flag(system_logger, logger),
        logger = erlang:system_info(system_logger),
        logger = erlang:system_flag(system_logger, undefined),
        undefined = erlang:system_info(system_logger),
        undefined = erlang:system_flag(system_logger, Me),
        Me = erlang:system_info(system_logger),
        true
    after
        erlang:system_flag(system_logger, Logger),
        erlang:system_flag(outstanding_system_requests_limit, Limit)
    end.
