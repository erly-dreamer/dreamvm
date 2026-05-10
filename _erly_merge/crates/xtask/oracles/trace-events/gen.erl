#!/usr/bin/env escript
%%! -noshell -sname rizer_trace_gen
main([Scenario, OutFile]) ->
    dbg:start(),
    Port = dbg:trace_port(file, OutFile),
    {ok, _} = dbg:tracer(port, Port),
    run(list_to_atom(Scenario), OutFile),
    dbg:stop(),
    timer:sleep(200),
    ok.

run(basic_procs, _OutFile) ->
    dbg:p(all, [procs]),
    Parent = self(),
    C1 = spawn(fun() ->
        register(child_one, self()),
        link(Parent),
        receive done -> ok end
    end),
    C2 = spawn(fun() ->
        receive done -> ok end
    end),
    timer:sleep(50),
    C1 ! done,
    C2 ! done,
    timer:sleep(50),
    dbg:p(all, clear);

run(call_return, _OutFile) ->
    code:ensure_loaded(lists),
    dbg:p(all, [call, return_to]),
    %% return_trace: produces call + return_from + return_to events
    dbg:tpl(lists, seq, [{'_', [], [{return_trace}]}]),
    %% exception_trace: produces call + exception_from when the function raises
    dbg:tpl(lists, nth, [{'_', [], [{exception_trace}]}]),
    _R = lists:seq(1, 3),
    catch lists:nth(999, [a, b, c]),
    timer:sleep(50),
    dbg:p(all, clear),
    dbg:ctpl(lists, seq),
    dbg:ctpl(lists, nth);

run(gc_events, _OutFile) ->
    dbg:p(all, [garbage_collection]),
    Pid = spawn(fun() ->
        _Big = lists:duplicate(100000, element),
        erlang:garbage_collect(),
        timer:sleep(50)
    end),
    timer:sleep(200),
    _ = Pid,
    dbg:p(all, clear);

run(send_recv, _OutFile) ->
    dbg:p(all, [send, 'receive', timestamp]),
    Parent = self(),
    Worker = spawn(fun() ->
        receive {ping, From} -> From ! pong end
    end),
    Worker ! {ping, Parent},
    receive pong -> ok end,
    timer:sleep(50),
    dbg:p(all, clear).
