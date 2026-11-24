-module(selected_custom_tracer).
-export([run/0, meta_target/1, meta_raise/1]).

run() ->
    Parent = self(),
    State = {Parent, {retained, make_ref(), [7, 8]}},
    Worker = spawn(fun() ->
        receive {send, Destination, Message} -> Destination ! Message end,
        receive stop -> ok end
    end),
    1 = erlang:trace(Worker, true,
                     [send, {tracer, 'Elixir.PortedNif.Native', State}]),
    {tracer, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(Worker, tracer),
    Payload = {payload, make_ref(), <<1, 2, 3>>},
    Worker ! {send, Parent, Payload},
    receive Payload -> ok after 1000 -> error(payload_timeout) end,
    receive
        {custom_trace, send, State, Worker, Payload, #{extra := Parent} = Options}
          when map_size(Options) =:= 1 -> ok
    after 1000 -> error(callback_timeout)
    end,
    badarg = try erlang:trace(Worker, true, [send, {tracer, Parent}]) of
        Unexpected -> {unexpected_replacement, Unexpected}
    catch error:Reason -> Reason
    end,
    {tracer, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(Worker, tracer),
    1 = erlang:trace(Worker, false, [send]),
    1 = erlang:trace(Worker, true, [send, {tracer, Parent}]),
    {tracer, Parent} = erlang:trace_info(Worker, tracer),
    1 = erlang:trace(Worker, false, [send]),
    %% A stopped process exits asynchronously; the process counts in
    %% process_domain_conflicts/0 must not race its exit.
    WorkerRef = erlang:monitor(process, Worker),
    Worker ! stop,
    receive {'DOWN', WorkerRef, process, Worker, normal} -> ok end,
    receive {custom_trace, _, _, _, _, _} -> error(duplicate_callback)
    after 0 -> ok
    end,
    ok = meta_callbacks(),
    ok = meta_exception_callback(),
    ok = process_domain_conflicts(),
    custom_tracer_ok.

%% Generic callbacks are deliberate: no optional call callback ABI is assumed.
meta_callbacks() ->
    MFA = {?MODULE, meta_target, 1},
    State = {self(), {meta_emit, make_ref(), [7, 8]}},
    1 = erlang:trace_pattern(MFA, true,
                            [{meta, 'Elixir.PortedNif.Native', State}]),
    {meta, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(MFA, meta),
    Payload = {meta_payload, make_ref(), <<4, 5>>},
    Payload = meta_target(Payload),
    receive
        {custom_meta, call, State, Tracee, {?MODULE, meta_target, [Payload]},
         #{timestamp := timestamp} = Options}
          when Tracee =:= self(), map_size(Options) =:= 1 -> ok
    after 1000 -> error(meta_callback_timeout)
    end,
    1 = erlang:trace_pattern(MFA, false, [meta]),
    RemoveState = {self(), {meta_remove, make_ref(), [7, 8]}},
    1 = erlang:trace_pattern(MFA, true,
                            [{meta, 'Elixir.PortedNif.Native', RemoveState}]),
    Payload = meta_target(Payload),
    {meta, []} = erlang:trace_info(MFA, meta),
    receive {custom_meta, _, _, _, _, _} -> error(unexpected_meta_callback)
    after 0 -> ok
    end.

meta_target(Value) -> Value.

%% Meta terminal frames ignore ordinary silent and retain their accepted tracer
%% even when the body publishes an unrelated breakpoint (erl_trace.c).
meta_exception_callback() ->
    MFA = {?MODULE, meta_raise, 1},
    State = {self(), {meta_emit, make_ref(), [7, 8]}},
    Spec = [{'_', [], [{exception_trace}]}],
    1 = erlang:trace(self(), true, [silent]),
    {flags, [silent]} = erlang:trace_info(self(), flags),
    1 = erlang:trace_pattern(MFA, Spec,
                            [{meta, 'Elixir.PortedNif.Native', State}]),
    Payload = {meta_exception, make_ref(), <<6, 7>>},
    Payload = try meta_raise(Payload) of
        _ -> error(meta_raise_returned)
    catch error:Reason -> Reason
    end,
    receive
        {custom_meta, call, State, Tracee, {?MODULE, meta_raise, [Payload]},
         #{timestamp := timestamp} = CallOptions}
          when Tracee =:= self(), map_size(CallOptions) =:= 1 -> ok
    after 1000 -> error(meta_exception_call_timeout)
    end,
    receive
        {custom_meta, exception_from, State, ExceptionTracee, MFA,
         #{extra := {error, Payload}, timestamp := timestamp} = Options}
          when ExceptionTracee =:= self(), map_size(Options) =:= 2 -> ok
    after 1000 -> error(meta_exception_callback_timeout)
    end,
    1 = erlang:trace_pattern(MFA, false, [meta]),
    1 = erlang:trace(self(), false, [silent]),
    receive {custom_meta, _, _, _, _, _} -> error(duplicate_meta_terminal)
    after 0 -> ok
    end.

meta_raise(Value) ->
    %% Changing another breakpoint must not invalidate this armed terminal.
    _ = erlang:trace_pattern({?MODULE, meta_target, 1}, false, [meta]),
    erlang:error(Value).


%% Bulk start_trace skips only active unequal tracers whose trace_status
%% callback does not return remove. Equal compound State is compared by value.
process_domain_conflicts() ->
    Session = erts_internal:trace_session_create(custom_domain, undefined, []),
    Workers = [spawn(fun() -> receive stop -> ok end end) || _ <- lists:seq(1, 4)],
    [Retained, Removed, Disabled, Fresh] = Workers,
    Payload = lists:duplicate(512, {retained, <<1, 2, 3>>}),
    State = {self(), {retained, make_ref(), Payload}},
    RemoveState = {self(), {meta_remove, make_ref(), Payload}},
    Module = 'Elixir.PortedNif.Native',
    1 = erts_internal:trace(Session, Retained, true, [send, {tracer, Module, State}]),
    1 = erts_internal:trace(Session, Removed, true, [send, {tracer, Module, RemoveState}]),
    1 = erts_internal:trace(Session, Disabled, true, [send, {tracer, Module, State}]),
    1 = erts_internal:trace(Session, Disabled, false, [send]),
    Before = length(processes()),
    Count = erts_internal:trace(Session, existing_processes, true, [send, {tracer, self()}]),
    Count = Before - 1,
    Before = length(processes()),
    {tracer, {Module, State}} = erts_internal:trace_info(Session, Retained, tracer),
    lists:foreach(fun(Pid) ->
        {tracer, Observer} = erts_internal:trace_info(Session, Pid, tracer),
        true = Observer =:= self()
    end, [Removed, Disabled, Fresh]),
    %% Complete option validation precedes the first existing-process mutation.
    badarg = try erts_internal:trace(Session, existing_processes, false, [send | invalid]) of
        _ -> unexpected_success
    catch error:Reason -> Reason
    end,
    {tracer, {Module, State}} = erts_internal:trace_info(Session, Retained, tracer),
    %% Decode a separately owned equal graph. Its list must traverse retained
    %% bounded comparison slices instead of reusing the installed State owner.
    CopiedState = binary_to_term(term_to_binary(State)),
    true = CopiedState =:= State,
    1 = erts_internal:trace(Session, existing_processes, true,
                            [send, {tracer, Module, CopiedState}]),
    {tracer, {Module, State}} = erts_internal:trace_info(Session, Retained, tracer),
    Before = erts_internal:trace(Session, existing_processes, false, [send]),
    Before = length(processes()),
    lists:foreach(fun(Pid) -> {flags, []} = erts_internal:trace_info(Session, Pid, flags) end, Workers),
    true = erts_internal:trace_session_destroy(Session),
    lists:foreach(fun(Pid) -> Pid ! stop end, Workers),
    ok.
