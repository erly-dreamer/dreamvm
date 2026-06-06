%% Phoenix-feature follow-on: telemetry:attach_many/4 + detach/1 round-trip probe.
%%
%% Exercises the `attach_many` path that the Phoenix-feature investigation
%% identified as untested (the prior #54/chunk-6 probe only called
%% `attach/4` individually).  `attach_many/4` takes a list of event names
%% and registers the same handler for all of them in one call.
%%
%% To exercise the `gen_server:call` inside `attach_many` through the
%% `apply_fun` trap+resume substrate (the proven path from #54 chunk 6),
%% this probe mirrors the `telemetry_handler_fire_probe` pattern exactly:
%% a `{key, fun}` pair list is passed to `lists:foreach`, and the outer
%% closure calls the inner fun -- giving two closure levels as in the
%% original proven probe.
%%
%% Sequence:
%%   1. Attach via two-level closure (same pattern as telemetry_handler_fire_probe).
%%   2. execute/3 each event, assert the handler fires.
%%   3. detach/1 the handler (also via two-level closure).
%%   4. execute/3 alpha again; assert NO message arrives (detach is complete).
%%
%% OTP source: telemetry.erl (hex telemetry 1.x), attach_many/4.
%%
%% Precondition: telemetry_handler_table must already be running (started via
%% KernelProcess by the test harness before calling this driver).
%%
%% Returns `ok` on success. Crashes (raises) on any assertion failure.
-module(telemetry_attach_many_probe).

-export([run/0]).

run() ->
    Self = self(),

    HandlerFn = fun(EventName, Measurements, _Metadata, _Config) ->
        Self ! {fired, EventName, Measurements}
    end,

    Events = [
        [probe, many, alpha],
        [probe, many, beta],
        [probe, many, gamma]
    ],

    %% 1. Attach via two-level closure pattern (mirrors telemetry_handler_fire_probe):
    %%    outer closure calls inner AttachFun; AttachFun calls attach_many.
    %%    This ensures the gen_server:call inside attach_many goes through the
    %%    apply_fun trap+resume substrate at the outer closure level.
    AttachFn = fun() ->
        ok = telemetry:attach_many(many_probe_handler, Events, HandlerFn, #{})
    end,
    lists:foreach(
        fun({_Key, F}) -> F() end,
        [{attach, AttachFn}]
    ),

    %% 2. Fire each event; execute/3 calls the handler synchronously via ETS lookup.
    ok = telemetry:execute([probe, many, alpha], #{count => 1}, #{}),
    receive
        {fired, [probe, many, alpha], #{count := 1}} -> ok
    after 2000 ->
        error({alpha_did_not_fire, timeout})
    end,

    ok = telemetry:execute([probe, many, beta], #{count => 2}, #{}),
    receive
        {fired, [probe, many, beta], #{count := 2}} -> ok
    after 2000 ->
        error({beta_did_not_fire, timeout})
    end,

    ok = telemetry:execute([probe, many, gamma], #{count => 3}, #{}),
    receive
        {fired, [probe, many, gamma], #{count := 3}} -> ok
    after 2000 ->
        error({gamma_did_not_fire, timeout})
    end,

    %% 3. Detach the handler (also via two-level closure to keep the substrate path).
    DetachFn = fun() ->
        ok = telemetry:detach(many_probe_handler)
    end,
    lists:foreach(
        fun({_Key, F}) -> F() end,
        [{detach, DetachFn}]
    ),

    %% 4. Fire alpha again; the handler is gone, so no message should arrive.
    ok = telemetry:execute([probe, many, alpha], #{count => 99}, #{}),
    receive
        {fired, [probe, many, alpha], _} ->
            error({handler_fired_after_detach, unexpected_message})
    after 500 ->
        ok  %% expected: no message
    end,

    ok.
