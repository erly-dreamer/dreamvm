%% Generation 1 of the reload/purge target driven by
%% convergence_fun_lifecycle.erl. Compiled to convergence_fun_gen_v1.beam so
%% that NO convergence_fun_gen.beam exists on any code path: both generations
%% are installed with code:load_binary/3, which keeps the fixture hermetic and
%% removes autoload from the differential. Without that, the post-delete calls
%% would silently resurrect generation 1 from disk and the result would
%% describe the harness's code path instead of fun semantics.
-module(convergence_fun_gen).
-export([generation/0, make_local/0, make_external/0, linger/1]).

generation() ->
    1.

%% A LOCAL fun: calling it always runs the generation that created it.
make_local() ->
    fun() -> {local_from_generation, 1} end.

%% An EXTERNAL fun: calling it always runs the latest loaded generation.
make_external() ->
    fun ?MODULE:generation/0.

%% Suspends INSIDE this generation's code. A process parked here is "running
%% old code" once a newer generation is loaded, which is the only condition
%% that blocks a soft purge and the only one a hard purge kills for. Holding a
%% dormant fun is deliberately NOT that condition in OTP 29.
linger(Parent) ->
    Parent ! {lingering, self(), 1},
    receive
        stop -> {stopped, 1}
    end.
