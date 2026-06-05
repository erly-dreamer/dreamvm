%% #54 chunk 6 regression probe: telemetry handler attach+execute.
%%
%% Proves that the real telemetry.beam handler dispatch works end-to-end now
%% that the no-op intercepts are gone and the apply_fun trap+resume substrate
%% (chunks 1-5) allows closures to park on gen_server:call receives.
%%
%% Exercises the specific path that was blocked pre-chunk-6:
%%   lists:foreach(fun({_Key, AttachFun}) -> AttachFun() end, Pairs)
%%
%% That is: a closure inside a HO BIF calls telemetry:attach/4, which calls
%% telemetry_handler_table:insert/4, which calls gen_server:call/2 -- a
%% selective receive with 5-second timeout. Pre-chunk-6 that park was
%% impossible; the intercept silenced it. Post-chunk-6 the native call works.
%%
%% Precondition: telemetry_handler_table gen_server must already be running
%% (started by the test harness via KernelProcess before calling this driver).
%%
%% Returns `ok` on success. Crashes (raises) on any assertion failure.
-module(telemetry_handler_fire_probe).

-export([run/0]).

run() ->
    Self = self(),

    %% Build a list of {key, attach_fun} pairs to simulate Phoenix.Logger's
    %% `for {key, fun} <- handlers do :telemetry.attach(...) end` pattern.
    HandlerFn = fun(EventName, _Measurements, _Metadata, _Config) ->
        Self ! {telemetry_fired, EventName}
    end,

    AttachPairs = [
        {handler_a, fun() ->
            ok = telemetry:attach(handler_a, [probe, event, a], HandlerFn, #{})
        end},
        {handler_b, fun() ->
            ok = telemetry:attach(handler_b, [probe, event, b], HandlerFn, #{})
        end}
    ],

    %% Attach via lists:foreach -- the HO-BIF + closure park path.
    lists:foreach(fun({_Key, AttachFun}) -> AttachFun() end, AttachPairs),

    %% Fire [probe, event, a].
    ok = telemetry:execute([probe, event, a], #{value => 42}, #{source => probe}),

    %% Assert handler_a received the event.
    receive
        {telemetry_fired, [probe, event, a]} -> ok
    after 2000 ->
        error({handler_a_did_not_fire, timeout})
    end,

    %% Fire [probe, event, b].
    ok = telemetry:execute([probe, event, b], #{value => 99}, #{}),

    %% Assert handler_b received the event.
    receive
        {telemetry_fired, [probe, event, b]} -> ok
    after 2000 ->
        error({handler_b_did_not_fire, timeout})
    end,

    ok.
