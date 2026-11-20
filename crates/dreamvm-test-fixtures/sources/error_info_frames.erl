%% The top stack frame of `erlang:error/2,3` and of the `erlang.beam` wrappers
%% that raise through it.
%%
%% OTP's authority: `error_3` (erts/emulator/beam/bif.c) keeps only a proper
%% list of `{error_info, Map}` options, the last one winning, and otherwise
%% behaves as `error/2`; `erts_build_mfa_item` (utils.c) puts the frame's
%% `{file, _}, {line, _}` before `{error_info, Map}`; and `make_preload`
%% (erts/emulator/utils) embeds preloaded modules such as `erlang` without
%% their `Line` chunk, so their frames carry no location. Error-info maps are
%% printed as sorted key lists because map iteration order is unspecified.
-module(error_info_frames).
-export([run/0, wrapper/1, direct/1]).

wrapper(X) -> error_with_info(badarg, [X]).
direct(X) -> erlang:error(badarg, [X], [{error_info, #{module => m}}]).
error_with_info(R, A) -> erlang:error(R, A, [{error_info, #{module => m}}]).

run() ->
    io:format("~0p~n", [[top(fun() -> ?MODULE:wrapper(1) end),
                          top(fun() -> ?MODULE:direct(1) end),
                          top(fun() -> erlang:error(x, [1], foo) end),
                          top(fun() -> erlang:error(x, [1], [bogus]) end),
                          top(fun() -> erlang:error(x, [1], []) end),
                          top(fun() -> erlang:error(x, [1], [{error_info, #{a => 1}},
                                                            {error_info, #{b => 2}}]) end),
                          top(fun() -> erlang:error(x, [1], [{error_info, not_a_map}]) end),
                          top(fun() -> erlang:error(x, [1], [{error_info, #{a => 1}} | tl]) end),
                          top(fun() -> erlang:system_monitor(foo) end),
                          top(fun() -> erlang:suspend_process(foo) end),
                          top(fun() -> erlang:process_display(self(), foo) end),
                          top(fun() -> erlang:send_after(-1, self(), x) end),
                          top(fun() -> erlang:send_after(x, self(), x) end),
                          top(fun() -> erlang:start_timer(10, 1.5, x) end),
                          top(fun() -> erlang:send_after(10, self(), x, [bogus]) end),
                          top(fun() -> erlang:start_timer(10, self(), x, [{abs, 'maybe'}]) end),
                          top(fun() -> erlang:start_timer(-1, self(), x, [{abs, false}]) end)]]).

top(F) ->
    try F() of
        V -> {returned, V}
    catch
        C:R:Stack ->
            [{M, Fn, Args, Info} | _] = Stack,
            {C, R, M, Fn, [shape(A) || A <- Args], [normalize(I) || I <- Info]}
    end.

shape(P) when is_pid(P) -> pid;
shape(X) -> X.

%% Keep the location's shape, not this checkout's path.
normalize({file, File}) -> {file, filename:basename(File)};
normalize({error_info, Map}) when is_map(Map) -> {error_info, lists:sort(maps:to_list(Map))};
normalize(Other) -> Other.
