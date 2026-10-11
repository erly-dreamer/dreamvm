%% Selected counters MagicRef vertical fixture.
%%
%% Every exported function executes real counters bytecode. The Rust harness
%% controls scheduler placement and one settlement retry, but never constructs
%% a counters result or calls a counters body directly.
-module(selected_counters_magic_ref).
-export([retry_new/0, retry_get/0, retry_info/0, retry_badopt/0,
         retry_add_error/0,
         local_all/0, errors/0,
         cross_sender/1, cross_receiver/1, gc_requester/1,
         send_continue/1, export_counter/1, release_counter/1,
         read_counter/1, await_one/0, wait/0]).

retry_new() ->
    Ref = counters:new(1, []),
    counters:get(Ref, 1).

retry_get() ->
    Ref = counters:new(1, []),
    counters:get(Ref, 1).

retry_info() ->
    Ref = counters:new(1, []),
    counters:info(Ref).

retry_badopt() ->
    try counters:new(0, bogus) of
        Value -> {unexpected, Value}
    catch
        Class:Reason:Stack ->
            [Frame | _] = Stack,
            {Class, Reason, Frame}
    end.

retry_add_error() ->
    try counters:add(bogus, 0, foo) of
        Value -> {unexpected, Value}
    catch
        Class:Reason:Stack -> {Class, Reason, Stack}
    end.

local_all() ->
    Atomics = counters:new(2, [atomics]),
    ok = counters:put(Atomics, 1, -9223372036854775808),
    ok = counters:add(Atomics, 1, 18446744073709551615),
    ok = counters:sub(Atomics, 1, -9223372036854775808),
    ok = counters:add(Atomics, 2, 18446744073709551615),
    A1 = counters:get(Atomics, 1),
    A2 = counters:get(Atomics, 2),
    #{size := Size, min := Min, max := Max, memory := Memory} =
        counters:info(Atomics),

    Write = counters:new(1, [write_concurrency]),
    ok = counters:put(Write, 1, 5),
    ok = counters:add(Write, 1, -6),
    ok = counters:sub(Write, 1, -2),
    W1 = counters:get(Write, 1),
    {A1, A2, W1, Size, Min, Max, Memory}.

errors() ->
    {
        capture(fun() -> counters:new(foo, foo) end),
        capture(fun() -> counters:new(foo, []) end),
        capture(fun() -> counters:new(18446744073709551616, []) end),
        capture(fun() -> counters:get(bogus, 0) end),
        capture(fun() -> counters:add(bogus, 0, foo) end),
        capture(fun() -> counters:sub(bogus, 0, foo) end),
        capture(fun() -> counters:sub({atomics, bogus}, 1, 1.5) end),
        capture(fun() -> counters:put(bogus, 0, foo) end),
        capture(fun() -> counters:info(bogus) end)
    }.

capture(Fun) ->
    try Fun() of
        Value -> {unexpected, Value}
    catch
        Class:Reason:Stack ->
            [Frame | _] = Stack,
            {Class, Reason, Frame}
    end.

cross_sender(Target) ->
    Ref = counters:new(1, [write_concurrency]),
    ok = counters:put(Ref, 1, 40),
    ok = counters:add(Ref, 1, 2),
    Target ! {counter, self(), Ref},
    sent.

cross_receiver(Observer) ->
    receive
        {counter, _Sender, Ref} ->
            Observer ! {held, self()},
            receive
                continue ->
                    Before = counters:get(Ref, 1),
                    ok = counters:sub(Ref, 1, 2),
                    {Before, counters:get(Ref, 1), counters:info(Ref)}
            end
    end.

gc_requester(Target) ->
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, 93105, major}
    ),
    receive
        {garbage_collect, 93105, true} -> ok
    end.

send_continue(Target) ->
    Target ! continue,
    continued.

export_counter(Observer) ->
    Ref = counters:new(1, [atomics]),
    ok = counters:put(Ref, 1, 73),
    Observer ! Ref,
    receive
        stop -> counters:get(Ref, 1)
    end.

release_counter(Target) ->
    Target ! stop,
    released.

read_counter(Ref) ->
    try counters:get(Ref, 1)
    catch
        error:badarg -> badarg
    end.

await_one() ->
    receive
        Message -> Message
    end.

wait() ->
    receive
        stop -> ok
    end.
