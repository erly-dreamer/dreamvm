%% Regression fixture for native-backed wrapper loading.
%%
%% `on_load_ok:answer/0` is registered as a native function by the scheduler
%% test. Lowering therefore stores a direct BifRef at this call site. The call
%% must still load on_load_ok.beam and run its -on_load hook before entering the
%% native body.
-module(native_wrapper_call).
-export([run/0]).

run() ->
    Before = code:is_loaded(on_load_ok),
    Answer = on_load_ok:answer(),
    After = code:is_loaded(on_load_ok),
    SideEffect = persistent_term:get(on_load_ok_key, missing),
    {Before, Answer, After, SideEffect}.
