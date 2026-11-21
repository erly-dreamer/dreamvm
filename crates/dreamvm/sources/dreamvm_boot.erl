%% DREAM's boot-time extensions to an OTP boot.
%%
%% The launcher passes `-s dreamvm_boot start App...` ahead of the command
%% line's own `-s`, `-run` and `-eval` instructions, so OTP's `init` runs it
%% after the boot script (`init:start_em/1`), exactly as it runs any `-s`:
%% a failure here is a boot failure, reported by `init` itself.
%%
%% `start/1` first spawns a watcher that tells the runtime when `init` reports
%% `started`, after the remaining start instructions, so the launcher's
%% readiness follows OTP's boot. A `-sname`/`-name` boot whose kernel started
%% no `net_sup` gets the bare `net_kernel`, which binds and registers the node
%% through the `epmd_module` as `net_sup` would have. It then adds the
%% `dream_ring_buffer` logger handler when `logger` runs, which routes every
%% event into the Rust ring buffer and `tracing` bridge alongside OTP's own
%% `default` handler, then starts the `dream.toml [boot] start_apps` and
%% `--start` applications in order with their dependencies.
-module(dreamvm_boot).
-export([start/0, start/1, await_started/0]).

%% `init` calls `start/0` for `-s dreamvm_boot start` with no applications.
start() ->
    start([]).

start(Applications) ->
    _ = spawn(fun announce_started/0),
    case whereis(net_kernel) =:= undefined andalso named_boot() of
        true -> _ = dreamvm_net_kernel:start_link();
        false -> ok
    end,
    %% A boot script without `kernel` (`-boot` of a custom script) has no logger.
    case whereis(logger) of
        undefined -> ok;
        _ -> ok = logger:add_handler(dream_ring_buffer, dreamvm_log_handler, #{})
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

ensure_started(Application) ->
    case application:ensure_all_started(Application) of
        {ok, _Started} -> ok;
        {error, Reason} -> erlang:error(Reason)
    end.
