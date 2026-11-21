%% DREAM's boot-time extensions to an OTP boot.
%%
%% The launcher passes `-s dreamvm_boot start App...` (an `erl`-family tool) or
%% `-s dreamvm_boot daemon App...` (`dreamvm daemon`) ahead of the command
%% line's own `-s`, `-run` and `-eval` instructions, so OTP's `init` runs it
%% after the boot script (`init:start_em/1`), exactly as it runs any `-s`:
%% a failure here is a boot failure, reported by `init` itself.
%%
%% Both first spawn a watcher that tells the runtime when `init` reports
%% `started`, after the remaining start instructions, so the launcher's
%% readiness follows OTP's boot. A `-sname`/`-name` boot whose kernel started
%% no `net_sup` gets the bare `net_kernel`, which binds and registers the node
%% through the `epmd_module` as `net_sup` would have. They then start the
%% `dream.toml [boot] start_apps` and `--start` applications in order with
%% their dependencies. `daemon` also adds the `dream_ring_buffer` logger
%% handler when `logger` runs, which routes every event into the Rust ring
%% buffer and `tracing` bridge alongside OTP's own `default` handler. An
%% `erl`-family tool leaves it out, so its log output is OTP's alone.
%%
%% `dreamvm run` ends the start instructions with `-s dreamvm_boot run_entry`, so
%% its entry function runs where `init` runs `-run` and `-eval`: in init's boot
%% process, after the instructions before it and before `init` reports
%% `started`. The runtime starts `call_entry/3`, which hands the entry to that
%% process and returns its result.
-module(dreamvm_boot).
-export([start/0, start/1, daemon/0, daemon/1, await_started/0, run_entry/0, call_entry/3]).

%% `init` calls `start/0` and `daemon/0` for an instruction with no applications.
start() ->
    start([]).

start(Applications) ->
    boot(Applications, false).

daemon() ->
    daemon([]).

daemon(Applications) ->
    boot(Applications, true).

boot(Applications, RingBuffer) ->
    _ = spawn(fun announce_started/0),
    case whereis(net_kernel) =:= undefined andalso named_boot() of
        true -> _ = dreamvm_net_kernel:start_link();
        false -> ok
    end,
    %% A boot script without `kernel` (`-boot` of a custom script) has no logger.
    case RingBuffer andalso whereis(logger) =/= undefined of
        true -> ok = logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{});
        false -> ok
    end,
    lists:foreach(fun ensure_started/1, Applications).

named_boot() ->
    init:get_argument(sname) =/= error orelse init:get_argument(name) =/= error.

announce_started() ->
    await_started(),
    ok = dreamvm_internal:boot_started().

%% Returns once `init` reports `started`, for a launcher that runs work on the booted node.
%% It may run before `erl_init` has registered `init`.
await_started() ->
    case whereis(init) of
        undefined ->
            receive after 1 -> ok end,
            await_started();
        _ ->
            case init:notify_when_started(self()) of
                started -> ok;
                ok -> receive {init, started} -> ok end
            end
    end.

%% Runs `dreamvm run`'s entry in init's boot process (`init:start_em/1`). The
%% caller registers itself until it has the boot process, so the entry runs with
%% no name of DREAM's registered.
run_entry() ->
    Caller = await_registered(dreamvm_run_caller),
    Caller ! {dreamvm_run_entry, self()},
    receive
        {dreamvm_run, Caller, Module, Function, Args} ->
            Result =
                try
                    {value, apply(Module, Function, Args)}
                catch
                    Class:Reason:Stacktrace -> {raise, Class, Reason, Stacktrace}
                end,
            Caller ! {dreamvm_run_result, self(), Result},
            ok
    end.

%% Hands the entry to `run_entry/0` and returns or raises what it did.
call_entry(Module, Function, Args) ->
    true = register(dreamvm_run_caller, self()),
    Boot = receive {dreamvm_run_entry, Pid} -> Pid end,
    true = unregister(dreamvm_run_caller),
    Monitor = monitor(process, Boot),
    Boot ! {dreamvm_run, self(), Module, Function, Args},
    receive
        {dreamvm_run_result, Boot, {value, Value}} ->
            demonitor(Monitor, [flush]),
            Value;
        {dreamvm_run_result, Boot, {raise, Class, Reason, Stacktrace}} ->
            demonitor(Monitor, [flush]),
            erlang:raise(Class, Reason, Stacktrace);
        {'DOWN', Monitor, process, Boot, Reason} ->
            exit(Reason)
    end.

await_registered(Name) ->
    case whereis(Name) of
        undefined ->
            receive after 1 -> ok end,
            await_registered(Name);
        Pid ->
            Pid
    end.

ensure_started(Application) ->
    case application:ensure_all_started(Application) of
        {ok, _Started} -> ok;
        {error, Reason} -> erlang:error(Reason)
    end.
