%% Registered-name monitor identity oracle.
%%
%% The Rust differential pins run/1 to a watcher on scheduler home 0 and a
%% target on home 1. otp/0 runs the same scenario under OTP with +S 2:2.
-module(registered_name_monitor_identity).

-export([otp/0, run/1, target/0]).

-define(NAME, dreamvm_name_monitor_target).

target() ->
    receive
        {spawn_target, From} ->
            Child = spawn(?MODULE, target, []),
            From ! {spawned, Child},
            target();
        {stop, From} ->
            From ! {stopping, self()},
            receive go -> ok end
    end.

otp() ->
    run(spawn(?MODULE, target, [])).

run(Target) ->
    true = register(?NAME, Target),
    Ref = monitor(process, ?NAME),
    {monitors, [{process, {?NAME, Node}}]} = process_info(self(), monitors),

    true = unregister(?NAME),
    Target ! {spawn_target, self()},
    receive {spawned, Replacement} -> ok end,
    true = register(?NAME, Replacement),
    exit(Target, {original_exit, 17}),
    receive
        {'DOWN', Ref, process, {?NAME, Node}, {original_exit, 17}} -> ok
    end,
    true = is_process_alive(Replacement),
    receive
        {'DOWN', Ref, process, _, _} -> error(duplicate_down)
    after 0 ->
        ok
    end,

    DemonitorRef = monitor(process, ?NAME),
    {monitors, [{process, {?NAME, Node}}]} = process_info(self(), monitors),
    true = unregister(?NAME),
    Replacement ! {spawn_target, self()},
    receive {spawned, Replacement2} -> ok end,
    true = register(?NAME, Replacement2),
    true = demonitor(DemonitorRef, [flush, info]),
    {monitors, []} = process_info(self(), monitors),

    ExitBarrier = monitor(process, Replacement),
    Replacement ! {stop, self()},
    receive {stopping, Replacement} -> ok end,
    Replacement ! go,
    receive {'DOWN', ExitBarrier, process, Replacement, normal} -> ok end,
    receive
        {'DOWN', DemonitorRef, process, _, _} -> error(demonitor_down)
    after 0 ->
        ok
    end,

    true = unregister(?NAME),
    exit(Replacement2, kill),
    {ok, name_shape, reassigned_exit, one_down, replacement_alive,
     demonitor_flush}.
