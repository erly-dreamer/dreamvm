#!/usr/bin/env escript
%%! -noshell -sname erly_trace_gen
%% `catch lists:nth(999, ...)` below deliberately swallows a
%% function-clause failure to drive an exception_trace event; OTP 29
%% deprecates the bare `catch` form and escript prints the deprecation
%% warning to stdout. Silence it so the warning does not leak into the
%% generator's output; the bare catch is exactly the fire-and-forget
%% shape intended.
-compile(nowarn_deprecated_catch).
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
    dbg:p(all, clear);

run(port_link, _OutFile) ->
    %% Exercise pid-to-port link/unlink (LinkPort / UnlinkPort variants).
    %% The emulator fires trace_proc(c_p, ..., am_link, Port) when a traced
    %% PID calls link/1 with a port target (bif.c:142-144).
    dbg:p(all, [procs, ports]),
    Port = erlang:open_port({spawn, "cat"}, []),
    link(Port),
    unlink(Port),
    erlang:port_close(Port),
    timer:sleep(50),
    dbg:p(all, clear).
