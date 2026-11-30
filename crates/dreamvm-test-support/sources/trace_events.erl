%% Trace-events fixture.
%%
%% Used by dreamvm-sched trace-hook integration tests to exercise the
%% return_to, send, recv, spawn, exit, and gc event emission paths.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_trace.c  (trace event shapes)
%%   - erts/preloaded/src/erlang.erl   (trace/3 API)
-module(trace_events).
-export([add/2, call_add/2, traced_call_add/2, profiled_call_add/2,
         deopt_call_add/2, send_msg/2, recv_one/0, spawn_child/0,
         do_gc/0, do_nothing_exit/0]).
-export([enable_receive_trace/2, enable_send_trace/2, builtin_module_trace/2]).
-export([open_ip_tracer/1, ip_tracer_owner/0, send_via_ip_tracer/3]).
-export([run_chain/1, chain_f/1, chain_g/1, chain_h/1]).
-export([message_process_dump/0, message_dump_worker/1, trace_wrapper_calls/0, message_trace_actions/0, message_trace_tracers/0, receive_trace_tracers/0,
         send_pattern_restored/0]).

-export([reject_bytecode_tracer/0, enabled/3, trace/5]).

%% Used for return_to and call tracing.
add(A, B) -> A + B.

%% Stacked-tail-call chain for the return_to *collapse* test (v0.7 trace
%% fidelity). `run_chain/1` calls `chain_f/1` NON-tail, so a real `run_chain`
%% frame remains for the tail chain to return to. `chain_f` tail-calls
%% `chain_g`, which tail-calls `chain_h`. With a `[local]` breakpoint on all
%% three of `chain_f`/`chain_g`/`chain_h` and the process carrying the
%% `return_to` flag, OTP collapses the whole stacked-tail chain into a SINGLE
%% `return_to` reporting the caller `{trace_events, run_chain, 1}` -- NOT one
%% `return_to` per stacked frame. OTP: `beam_bp.c` `do_call_trace` pushes only
%% ONE `beam_return_to_trace` frame per contiguous trace run (the
%% `!return_to_trace` guard), and `i_return_to_trace`
%% (`emu/trace_instrs.tab`) walks the continuation chain past intervening
%% trace frames before reading the single real CP.
run_chain(X) ->
    R = chain_f(X),
    {ok, R}.

chain_f(X) -> chain_g(X + 1).

chain_g(X) -> chain_h(X + 1).

chain_h(X) -> X * 2.

%% Calls add/2 twice so the first call is not the last, ensuring a
%% Return opcode fires when add/2 returns to call_add/2 for the first call.
call_add(A, B) ->
    R1 = add(A, B),
    R2 = add(R1, A),
    R2.

%% Enables a required semantic mode before reaching the same local arithmetic
%% chain. Native tiers must step aside while process call tracing is active so
%% the interpreter retains the call-observation seam.
traced_call_add(A, B) ->
    1 = erlang:trace(self(), true, [call]),
    call_add(A, B).

%% Enables call-count profiling before reaching the retained arithmetic entry.
%% Returning the observed count makes the authority semantically observable in
%% addition to proving that native execution stepped aside.
profiled_call_add(A, B) ->
    1 = erlang:trace_pattern({?MODULE, add, 2}, true, [call_count]),
    Result = call_add(A, B),
    Count = erlang:trace_info({?MODULE, add, 2}, call_count),
    1 = erlang:trace_pattern({?MODULE, add, 2}, false, [call_count]),
    {Result, Count}.

%% Supplies non-fixnum operands to the retained fixnum-specialized entry. The
%% native guard must exit to bytecode, which performs the exact float addition.
deopt_call_add(A, B) ->
    trunc(add(A + 0.0, B + 0.0)).

%% Sends a message to a pid and returns the message.
send_msg(To, Msg) ->
    To ! Msg,
    Msg.

%% Public trace/3 wrapper used by host-runtime boundary tests. Calling through
%% real bytecode proves the author-facing API, including the wants_process BIF
%% context, rather than mutating ProcessFlags from the test.
enable_receive_trace(Pid, Tracer) ->
    erlang:trace(Pid, true, ['receive', {tracer, Tracer}]).

enable_send_trace(Pid, Tracer) ->
    erlang:trace(Pid, true, [send, {tracer, Tracer}]).

%% Waits to receive one message and returns it.
recv_one() ->
    receive
        M -> M
    after 0 ->
        no_message
    end.

%% Spawns a child process that immediately exits.
spawn_child() ->
    erlang:spawn(trace_events, do_nothing_exit, []).

do_nothing_exit() ->
    ok.

%% Explicitly requests a GC (to trigger the gc_requested flag path).
do_gc() ->
    erlang:garbage_collect(),
    ok.

%% Keep the driver owned by a live process after the setup caller returns.
open_ip_tracer(Owner) ->
    Port = open_port({spawn, "trace_ip_drv 0 200 2"}, [eof]),
    true = erlang:port_connect(Port, Owner),
    true = unlink(Port),
    Port.

ip_tracer_owner() ->
    receive stop -> ok end.

send_via_ip_tracer(To, Msg, Port) ->
    1 = erlang:trace(self(), true, [send, call, {tracer, Port}]),
    1 = erlang:trace(self(), false, [call]),
    send_msg(To, Msg).

%% Exercise the public wrapper before the shared selected legacy producer.
builtin_module_trace(Target, Tracer) ->
    1 = erlang:trace(Target, true, ['receive', {tracer, erl_tracer, Tracer}]),
    {tracer, Tracer} = erlang:trace_info(Target, tracer),
    1 = erlang:trace(Target, false, ['receive']),
    Missing = try erlang:trace(Target, nope,
                              [{tracer, nonexistent_trace_module, Tracer}]) of
                  Value -> {unexpected, Value}
              catch error:Reason -> Reason
              end,
    undef = Missing,
    Unregistered = try erlang:trace(Target, nope, [{tracer, lists, Tracer}]) of
                       Value2 -> {unexpected, Value2}
                   catch error:Reason2 -> Reason2
                   end,
    badarg = Unregistered,
    builtin_module_ok.

%% Ordinary bytecode callbacks do not satisfy OTP's tracer NIF contract.

reject_bytecode_tracer() ->
    Result = try erlang:trace(self(), true, [send, {tracer, ?MODULE, self()}]) of
        Accepted -> {accepted, Accepted}
    catch error:badarg -> badarg
    end,
    Marker = receive {bytecode_tracer_callback, _} -> callback_ran
             after 0 -> no_callback end,
    {Result, Marker}.

enabled(Tag, Collector, _) ->
    Collector ! {bytecode_tracer_callback, Tag},
    trace.

trace(Tag, Collector, _, _, _) ->
    Collector ! {bytecode_tracer_callback, Tag},
    ok.

%% process_dump observes the original send worker stack, not an empty context.
%% Check only its binary/nonempty contract, not VM-specific frame formatting.
message_process_dump() ->
    Parent = self(),
    {P, Watch} = spawn_monitor(?MODULE, message_dump_worker, [Parent]),
    NonemptyDump = {'andalso',{is_binary,{process_dump}},
        {'>',{byte_size,{process_dump}},0}},
    Spec = [{['_','$1'],[{'=:=','$1',hit}],[{message,NonemptyDump}]}],
    Prior = send_pattern(),
    Events = try
        1 = erlang:trace_pattern(send, Spec, []),
        1 = erlang:trace(P, true, [send]),
        P ! send,
        receive {done,P} -> ok after 10000 -> error(worker_timeout) end,
        Ref = erlang:trace_delivered(P),
        receive {trace_delivered,P,Ref} -> ok after 10000 -> error(trace_timeout) end,
        message_dump_events(P, Parent)
    after
        erlang:trace(P, false, [all]),
        1 = erlang:trace_pattern(send, Prior, []),
        P ! stop
    end,
    receive {'DOWN',Watch,process,P,normal} -> ok after 5000 -> error(exit_timeout) end,
    io:format("PROCESS_DUMP=~0p~n", [Events]).

%% The legacy send match specification (true, false or a program), so a probe
%% can put back exactly what its caller had installed.
send_pattern() ->
    {match_spec, Pattern} = erlang:trace_info(send, match_spec),
    Pattern.

%% Control: probes that install their own legacy send pattern leave the one
%% the caller installed, here `false`, rather than a default.
send_pattern_restored() ->
    1 = erlang:trace_pattern(send, false, []),
    message_process_dump(),
    message_trace_tracer(default, pid),
    io:format("SEND_PATTERN=~w~n", [erlang:trace_info(send, match_spec)]).

message_dump_worker(Parent) ->
    receive
        send -> Parent ! hit, Parent ! {done,self()}, message_dump_worker(Parent);
        stop -> ok
    end.

message_dump_events(P, Parent) ->
    receive
        {trace,P,send,Message,Parent} -> [{send,Message}|message_dump_events(P,Parent)];
        {trace,P,send,Message,Parent,Result} -> [{send,Message,Result}|message_dump_events(P,Parent)]
    after 0 -> []
    end.

%% The real public wrappers call keyfind while checking tracer modules.
%% Observe those calls with their original caller instead of making a fake
%% keyfind call solely to trigger tracing. OTP erlang.erl keeps both wrappers.
trace_wrapper_calls() ->
    lists:foreach(fun(Mode) ->
        Tracer = spawn(fun() -> wrapper_collect([]) end),
        erlang:trace_pattern({lists, keyfind, 3},
                             [{'_', [], [{message, {caller}}]}],
                             [local, call_count]),
        erlang:trace(self(), true, [call, {tracer, Tracer}]),
        case Mode of
            flags -> ok;
            pattern -> erlang:trace_pattern({erlang, abs, 1}, true, [call_count])
        end,
        erlang:trace(self(), false, [call]),
        Ref = erlang:trace_delivered(self()),
        receive {trace_delivered, _, Ref} -> ok
        after 5000 -> error(trace_barrier_timeout)
        end,
        Count = erlang:trace_info({lists, keyfind, 3}, call_count),
        Tracer ! {finish, self()},
        Events = receive {events, Messages} -> Messages
                 after 5000 -> error(collector_timeout)
                 end,
        Normalized = lists:map(fun
            ({trace, Pid, call, {lists, keyfind, [Flag, 1, Flags]}, Caller})
              when Pid =:= self() -> {Flag, Flags, Caller}
        end, Events),
        io:format("TRACE_WRAPPER=~w~n", [{Mode, Count, Normalized}])
    end, [flags, pattern]),
    ok.

wrapper_collect(Events) ->
    receive
        {finish, Parent} -> Parent ! {events, lists:reverse(Events)};
        Event -> wrapper_collect([Event | Events])
    end.

%% A real send program changes only its captured session through the original
%% trace action. Repeating it distinguishes trace's changed result from the
%% unconditional true returned by one-flag enable and disable actions.
message_trace_actions() ->
    lists:foreach(fun(Named) ->
        Session = case Named of
            default -> default;
            named -> trace:session_create(message_actions, self(), [])
        end,
        try
            lists:foreach(fun(Mode) -> message_trace_action(Session, Named, Mode) end,
                          [enable, enable_for, disable, disable_for, trace, trace_for])
        after
            case Session of
                default -> ok;
                _ -> true = trace:session_destroy(Session)
            end
        end
    end, [default, named]),
    ok.

message_trace_action(Session, Named, Mode) ->
    Parent = self(),
    Prior = send_pattern(),
    {P, Watch} = spawn_monitor(?MODULE, message_dump_worker, [Parent]),
    Action = case Mode of
        enable -> {enable_trace, procs};
        enable_for -> {enable_trace, {const,P}, procs};
        disable -> {disable_trace, procs};
        disable_for -> {disable_trace, {const,P}, procs};
        trace -> {trace, [], [procs]};
        trace_for -> {trace, {const,P}, [], [procs]}
    end,
    Flags = case Mode of
        disable -> [send,procs];
        disable_for -> [send,procs];
        _ -> [send]
    end,
    Spec = [{['_',hit],[],[{message,{{Mode,Action,Action}}}]}],
    case Session of
        default ->
            1 = erlang:trace_pattern(send, Spec, []),
            1 = erlang:trace(P, true, Flags);
        _ ->
            1 = trace:send(Session, Spec, []),
            1 = trace:process(Session, P, true, Flags)
    end,
    P ! send,
    receive {done,P} -> ok after 10000 -> error(worker_timeout) end,
    Ref = erlang:trace_delivered(P),
    receive {trace_delivered,P,Ref} -> ok after 10000 -> error(trace_timeout) end,
    Events = message_dump_events(P, Parent),
    {flags, After} = case Session of
        default -> erlang:trace_info(P, flags);
        _ -> trace:info(Session, P, flags)
    end,
    case Session of
        default ->
            1 = erlang:trace(P, false, [all]),
            1 = erlang:trace_pattern(send, Prior, []);
        _ ->
            1 = trace:process(Session, P, false, [all]),
            1 = trace:send(Session, true, [])
    end,
    P ! stop,
    receive {'DOWN',Watch,process,P,normal} -> ok after 5000 -> error(exit_timeout) end,
    io:format("TRACE_ACTION=~w~n", [{Named,Mode,lists:member(procs,After),Events}]).

%% Tracer tuple actions can reroute the triggering send. Invalid tuples and
%% named-session tracer replacements instead yield the original EXIT result.
message_trace_tracers() ->
    lists:foreach(fun(Named) ->
        lists:foreach(fun(Kind) -> message_trace_tracer(Named, Kind) end,
                      [pid, module, invalid])
    end, [default, named]),
    ok.

message_trace_tracer(Named, Kind) ->
    Parent = self(),
    Other = spawn(fun() -> wrapper_collect([]) end),
    {P, Watch} = spawn_monitor(?MODULE, message_dump_worker, [Parent]),
    Session = case Named of
        default -> default;
        named -> trace:session_create(message_tracers, Parent, [])
    end,
    Tracer = case Kind of
        pid -> {tracer, Other};
        module -> {tracer, erl_tracer, Other};
        invalid -> {tracer, 42}
    end,
    Spec = [{['_',hit],[],[{message,{trace,[],{const,[Tracer]}}}]}],
    Prior = send_pattern(),
    Result = try
        case Session of
            default ->
                1 = erlang:trace_pattern(send, Spec, []),
                1 = erlang:trace(P, true, [send]);
            _ ->
                1 = trace:send(Session, Spec, []),
                1 = trace:process(Session, P, true, [send])
        end,
        P ! send,
        receive {done,P} -> ok after 10000 -> error(worker_timeout) end,
        receive hit -> ok after 10000 -> error(payload_timeout) end,
        Ref = erlang:trace_delivered(P),
        receive {trace_delivered,P,Ref} -> ok after 10000 -> error(trace_timeout) end,
        OldEvents = message_dump_events(P, Parent),
        Info = case Session of
            default -> erlang:trace_info(P, tracer);
            _ -> trace:info(Session, P, tracer)
        end,
        Other ! {finish, Parent},
        Raw = receive {events, Messages} -> Messages
              after 5000 -> error(collector_timeout)
              end,
        NewEvents = lists:map(fun
            ({trace, Tracee, send, Message, Target})
              when Tracee =:= P, Target =:= Parent -> {send,Message};
            ({trace, Tracee, send, Message, Target, Res})
              when Tracee =:= P, Target =:= Parent -> {send,Message,Res}
        end, Raw),
        {Info =:= {tracer,Other}, OldEvents, NewEvents}
    after
        case Session of
            default ->
                erlang:trace(P, false, [all]),
                1 = erlang:trace_pattern(send, Prior, []);
            _ -> true = trace:session_destroy(Session)
        end,
        P ! stop,
        exit(Other, kill)
    end,
    receive {'DOWN',Watch,process,P,normal} -> ok after 5000 -> error(exit_timeout) end,
    {InfoMatches, Old, New} = Result,
    io:format("TRACE_TRACER=~w~n", [{Named,Kind,InfoMatches,Old,New}]).

%% Receive TRACE programs have no current process for trace-changing actions.
receive_trace_tracers() ->
    lists:foreach(fun(Named) ->
        Session = case Named of
            default -> default;
            named -> trace:session_create(receive_tracers, self(), [])
        end,
        lists:foreach(fun(Kind) ->
            Tracer = case Kind of
                pid -> {tracer, self()};
                module -> {tracer, erl_tracer, self()};
                invalid -> {tracer, 42}
            end,
            Spec = [{['_','_','_'],[],[{message,{trace,[],{const,[Tracer]}}}]}],
            Result = try
                case Session of
                    default -> erlang:trace_pattern('receive', Spec, []);
                    _ -> trace:recv(Session, Spec, [])
                end
            catch error:Reason -> Reason end,
            io:format("RECEIVE_TRACER=~w~n", [{Named,Kind,Result}])
        end, [pid,module,invalid]),
        case Session of
            default -> ok;
            _ -> true = trace:session_destroy(Session)
        end
    end, [default,named]),
    ok.
